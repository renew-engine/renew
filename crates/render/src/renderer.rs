//! The renderer's long-lived half: GPU resources behind handles, the
//! shared bind group layouts and the pipelines built from them.

use renew_math::Aabb3;
use renew_mesh::{MeshData, Submesh};
use renew_rhi::{
    BindEntry, BindGroup, BindGroupLayout, BlendState, ColorTargetState, ColorWrites, Compare,
    DepthStencilState, Device, DrawList, Extent, Facing, Format, GraphicsPipeline,
    GraphicsPipelineDesc, Image, ImageDesc, ImageRegion, LayoutEntry, Mesh, MeshDesc, Sampler,
    SamplerInfo, Stages, StaticBuffer, StepMode, Stream, VertexAttr, VertexFormat, VertexLayout,
    Wrap,
};

use crate::cluster::LightClusters;
use crate::compose::Scratch;
use crate::error::RenderError;
use crate::extension::Phase;
use crate::frame::Tonemap;
use crate::geometry::{MeshOptions, SKINNED_STRIDE, STATIC_STRIDE, pack_mesh};
use crate::handle::{
    MaterialHandle, MeshHandle, Pool, RenderTargetHandle, SamplerHandle, TextureHandle,
};
use crate::material::{MATERIAL_RECORD_BYTES, Material};
use crate::stats::FrameStats;
use crate::texture::{
    Address, CubeTextureDesc, Filter, Mips, SamplerDesc, TextureDesc, TextureFormat,
};

/// Embedded SPIR-V, compiled by `shaders/compile.sh`.
mod spv {
    pub(super) static MESH_STATIC_VS: &[u8] = include_bytes!("../shaders/mesh_static.vert.spv");
    pub(super) static MESH_SKINNED_VS: &[u8] = include_bytes!("../shaders/mesh_skinned.vert.spv");
    pub(super) static OUTLINE_STATIC_VS: &[u8] =
        include_bytes!("../shaders/outline_static.vert.spv");
    pub(super) static OUTLINE_SKINNED_VS: &[u8] =
        include_bytes!("../shaders/outline_skinned.vert.spv");
    pub(super) static DEPTH_STATIC_VS: &[u8] = include_bytes!("../shaders/depth_static.vert.spv");
    pub(super) static DEPTH_SKINNED_VS: &[u8] = include_bytes!("../shaders/depth_skinned.vert.spv");
    pub(super) static LIT_FS: &[u8] = include_bytes!("../shaders/lit.frag.spv");
    pub(super) static DEPTH_FS: &[u8] = include_bytes!("../shaders/depth.frag.spv");
    pub(super) static PREPASS_FS: &[u8] = include_bytes!("../shaders/prepass.frag.spv");
    pub(super) static OUTLINE_FS: &[u8] = include_bytes!("../shaders/outline.frag.spv");
    pub(super) static FULLSCREEN_VS: &[u8] = include_bytes!("../shaders/fullscreen.vert.spv");
    pub(super) static SKY_FS: &[u8] = include_bytes!("../shaders/sky.frag.spv");
    pub(super) static RESOLVE_FS: &[u8] = include_bytes!("../shaders/resolve.frag.spv");
    pub(super) static CLEAR_FS: &[u8] = include_bytes!("../shaders/clear.frag.spv");
    pub(super) static LINE_VS: &[u8] = include_bytes!("../shaders/debug_line.vert.spv");
    pub(super) static LINE_FS: &[u8] = include_bytes!("../shaders/debug_line.frag.spv");
    pub(super) static BILLBOARD_VS: &[u8] = include_bytes!("../shaders/billboard.vert.spv");
    pub(super) static BILLBOARD_FS: &[u8] = include_bytes!("../shaders/billboard.frag.spv");
    pub(super) static BILLBOARD_SCENE_VS: &[u8] =
        include_bytes!("../shaders/billboard_scene.vert.spv");
    pub(super) static BILLBOARD_SCENE_FS: &[u8] =
        include_bytes!("../shaders/billboard_scene.frag.spv");
}

/// The most shadow-casting local lights one view can be given.
pub(crate) const MAX_LOCAL_SHADOWS: u32 = 64;
/// Material records the table starts with room for.
const INITIAL_MATERIALS: usize = 64;
/// Set in an instance's material index when the record is read from the
/// frame's own stream of changed materials rather than from the table.
pub(crate) const MATERIAL_OVERRIDE_BIT: u32 = 0x8000_0000;
/// A material slot whose record in the table is current.
const NOT_PENDING: u32 = u32::MAX;
/// Frames a changed material record must stay unchanged before it counts
/// as settled (more than any swapchain keeps in flight).
const SETTLE_FRAMES: u32 = 8;
/// Settled records carried in the frame's stream before they are folded
/// into the table in one write (64 KiB a frame at most).
const FOLD_SETTLED_RECORDS: usize = 256;

/// The format of the scene colour target every view shades into.
pub(crate) const HDR_FORMAT: Format = Format::Rgba16Float;
/// The format of every depth target and shadow map.
pub(crate) const DEPTH_FORMAT: Format = Format::Depth32Float;
/// The format of the prepass normal target.
pub(crate) const NORMAL_FORMAT: Format = Format::Rgba8Unorm;
/// The format a render target resolves to, sampled later as a texture.
pub(crate) const TARGET_FORMAT: Format = Format::Rgba8Srgb;
/// Bytes of push constants the mesh, sky and outline pipelines declare.
pub(crate) const SCENE_PUSH_BYTES: u32 = 16;
/// Bytes of push constants the line and billboard pipelines declare.
pub(crate) const OVERLAY_PUSH_BYTES: u32 = 128;
/// Bytes of push constants the resolve pipeline declares.
pub(crate) const RESOLVE_PUSH_BYTES: u32 = 32;

/// Sizes and limits fixed when a renderer is created. Every value is
/// bounded on the way in: shadow sizes to what the device can hold,
/// `max_local_shadows` to `1..=64`, `max_joints` to at least one, and an
/// `anisotropy` that is not a number to off.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RendererDesc {
    /// The format of the target handed to the render calls.
    pub output_format: Format,
    /// Texels along one side of each sun shadow cascade.
    pub shadow_map_size: u32,
    /// Texels along one side of a spot light's shadow map, or one face of
    /// a point light's.
    pub local_shadow_size: u32,
    /// How many of the nearest shadow-casting spot and point lights get
    /// shadow maps each frame.
    pub max_local_shadows: u32,
    /// The most joints one skinned draw may use.
    pub max_joints: u32,
    /// Anisotropy of the default sampler; one turns it off.
    pub anisotropy: f32,
}

impl Default for RendererDesc {
    fn default() -> Self {
        Self {
            output_format: Format::Rgba8Srgb,
            shadow_map_size: 2048,
            local_shadow_size: 512,
            max_local_shadows: 4,
            max_joints: 256,
            anisotropy: 8.0,
        }
    }
}

/// An uploaded mesh.
pub(crate) struct GpuMesh {
    pub mesh: Mesh,
    pub skinned: bool,
    pub bounds: Aabb3,
    pub submeshes: Vec<Submesh>,
    pub joint_count: u32,
}

/// An uploaded texture.
pub(crate) struct GpuTexture {
    pub image: Image,
    pub cube: bool,
    /// The texture alone under the default sampler, for billboards.
    pub group: Option<BindGroup>,
}

/// A material and the textures it binds.
pub(crate) struct GpuMaterial {
    pub desc: Material,
    pub textures: BindGroup,
}

/// The images one target's views shade into.
pub(crate) struct SceneImages {
    pub color: Image,
    pub depth: Image,
    pub normals: Image,
    pub extent: Extent,
    /// The colour image under a clamped linear sampler, for the resolve.
    pub resolve_group: BindGroup,
    /// A number no other set of scene images of this renderer has had.
    pub generation: u32,
}

/// An offscreen target: its scene images and the image views resolve into.
pub(crate) struct GpuTarget {
    pub scene: SceneImages,
    pub output: Image,
    pub texture: TextureHandle,
    /// The generation of the pool slot the target lives in.
    pub generation: u32,
}

/// The bind group layouts every pipeline is built from.
pub(crate) struct Layouts {
    /// Set 0: passes, instances, joints, materials.
    pub scene: BindGroupLayout,
    /// Set 1: a material's five textures.
    pub textures: BindGroupLayout,
    /// Set 2: globals, lights, clusters, shadow views, shadow maps, sky.
    pub lighting: BindGroupLayout,
    /// One sampled image: the resolve's source, a billboard's texture.
    pub single: BindGroupLayout,
}

/// What a mesh pipeline draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PipelineKind {
    /// The lit surface into the HDR target.
    Lit,
    /// The inverted outline hull into the HDR target.
    Outline,
    /// Depth and normals.
    Prepass,
    /// Depth only, no fragment stage.
    Shadow,
    /// Depth only, discarding below the alpha cutoff.
    ShadowMasked,
}

/// Everything that distinguishes one mesh pipeline from another.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is an independent piece of pipeline state"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PipelineKey {
    pub kind: PipelineKind,
    pub skinned: bool,
    pub double_sided: bool,
    pub blended: bool,
    /// Whether triangles reach the screen with their winding reversed (a
    /// mirrored transform seen through an ordinary view, or the reverse),
    /// so the other side must be culled.
    pub flipped: bool,
    /// Bit pattern of the material's depth bias.
    pub bias: u32,
}

/// The pipelines that do not depend on a material.
pub(crate) struct FixedPipelines {
    /// Sky where nothing nearer was drawn.
    pub sky: GraphicsPipeline,
    /// Sky over everything in the viewport, resetting depth.
    pub sky_clear: GraphicsPipeline,
    /// Depth reset in the viewport, colour kept.
    pub depth_clear: GraphicsPipeline,
    /// Depth and normals reset in the viewport of a prepass.
    pub prepass_clear: GraphicsPipeline,
    /// Scene colour to the output target.
    pub resolve_output: GraphicsPipeline,
    /// Scene colour to a render target's image.
    pub resolve_target: GraphicsPipeline,
    /// Depth-tested lines into the HDR target.
    pub lines_scene: GraphicsPipeline,
    /// Overlay lines onto the output target.
    pub lines_output: GraphicsPipeline,
    /// Overlay lines onto a render target's image.
    pub lines_target: GraphicsPipeline,
    /// Depth-tested billboards into the HDR target.
    pub billboards_scene: GraphicsPipeline,
    /// Overlay billboards onto the output target.
    pub billboards_output: GraphicsPipeline,
    /// Overlay billboards onto a render target's image.
    pub billboards_target: GraphicsPipeline,
}

/// The per-frame byte streams the shaders read.
pub(crate) struct Streams {
    pub passes: Stream,
    pub instances: Stream,
    /// Which instance record each drawn instance of each pass uses.
    pub draw_indices: Stream,
    pub joints: Stream,
    pub globals: Stream,
    pub lights: Stream,
    pub cells: Stream,
    pub indices: Stream,
    pub shadow_views: Stream,
    pub lines: Stream,
    pub billboards: Stream,
    /// This frame's records of materials whose table record is stale.
    pub materials: Stream,
}

/// The scene renderer: owns GPU meshes, textures, samplers and materials
/// behind handles, and turns a [`Frame`](crate::Frame) into a picture.
pub struct Renderer {
    pub(crate) device: Device,
    pub(crate) desc: RendererDesc,
    pub(crate) layouts: Layouts,
    pub(crate) meshes: Pool<GpuMesh>,
    pub(crate) textures: Pool<GpuTexture>,
    pub(crate) samplers: Pool<Sampler>,
    pub(crate) materials: Pool<GpuMaterial>,
    pub(crate) targets: Pool<GpuTarget>,
    /// Packed records of every material slot: the mirror of the buffer
    /// the shaders read.
    pub(crate) material_bytes: Vec<u8>,
    /// The material table on the device; it keeps its contents. A record
    /// that changes is not written into it (a write to a buffer that
    /// frames in flight read would wait for them): it rides each frame's
    /// own stream until enough changed records have settled to be folded
    /// in with one write.
    pub(crate) material_buffer: StaticBuffer,
    /// Slots whose table record is stale, in the order their records are
    /// written into the frame's stream.
    pub(crate) material_pending: Vec<u32>,
    /// Per slot: its place in `material_pending`, or `NOT_PENDING`.
    pub(crate) material_override: Vec<u32>,
    /// Per slot: the material frame in which its record last changed.
    pub(crate) material_changed: Vec<u32>,
    /// Counts frames, for telling settled records from animated ones.
    pub(crate) material_frame: u32,
    /// Synchronous writes into the material table so far (creation,
    /// growth and folds); each one waits for the frames in flight.
    pub(crate) material_table_writes: u32,
    /// Bytes written synchronously into the table since the last frame.
    pub(crate) material_table_bytes: u64,
    /// Values replaced while packing materials since the last frame.
    pub(crate) pending_repairs: u32,
    /// Bind groups of billboards that name their own sampler.
    pub(crate) billboard_groups: Vec<(TextureHandle, SamplerHandle, BindGroup)>,
    pub(crate) pipelines: Vec<(PipelineKey, GraphicsPipeline)>,
    pub(crate) fixed: FixedPipelines,
    pub(crate) streams: Streams,
    pub(crate) shadow_sampler: Sampler,
    pub(crate) clamp_sampler: Sampler,
    pub(crate) panorama_sampler: Sampler,
    pub(crate) sun_shadow_map: Image,
    pub(crate) local_shadow_map: Image,
    /// Tiles along one side of the local shadow atlas.
    pub(crate) local_tiles: u32,
    pub(crate) output_scene: Option<SceneImages>,
    /// The next number handed to a new set of scene images.
    pub(crate) next_generation: u32,
    /// Whether both shadow maps have been rendered at least once; the
    /// device refuses to sample an image nothing was ever drawn into.
    pub(crate) shadow_maps_ready: bool,
    /// Render targets (slot, generation) that have been rendered at least once.
    pub(crate) ready_targets: Vec<(u32, u32)>,
    /// The post chain of the output target, built when first asked for.
    pub(crate) post: Option<renew_post::PostStack>,
    /// Whether the chain's inputs must be bound again, and whether they
    /// were last bound with the prepass normals.
    pub(crate) post_stale: bool,
    pub(crate) post_normals: bool,
    /// The primary output view's view-projection last frame.
    pub(crate) previous_view_projection: Option<renew_math::Mat4>,
    pub(crate) scene_group: Option<BindGroup>,
    pub(crate) lighting_group: Option<BindGroup>,
    /// The sky textures the lighting group was built with.
    pub(crate) lighting_sky: (TextureHandle, TextureHandle),
    pub(crate) draw_lists: Vec<DrawList>,
    pub(crate) clusters: LightClusters,
    pub(crate) scratch: Scratch,
    pub(crate) stats: FrameStats,
    white: TextureHandle,
    black: TextureHandle,
    flat_normal: TextureHandle,
    black_cube: TextureHandle,
    default_sampler: SamplerHandle,
    default_material: MaterialHandle,
}

impl core::fmt::Debug for Renderer {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Renderer")
            .field("desc", &self.desc)
            .field("pipelines", &self.pipelines.len())
            .finish_non_exhaustive()
    }
}

/// How many levels a full mip chain has.
fn full_mip_count(width: u32, height: u32) -> u32 {
    32 - width.max(height).max(1).leading_zeros()
}

fn to_wrap(address: Address) -> Wrap {
    match address {
        Address::Repeat => Wrap::Repeat,
        Address::MirroredRepeat => Wrap::MirrorRepeat,
        Address::ClampToEdge => Wrap::ClampToEdge,
    }
}

fn to_filter(filter: Filter) -> renew_rhi::Filter {
    match filter {
        Filter::Nearest => renew_rhi::Filter::Nearest,
        Filter::Linear => renew_rhi::Filter::Linear,
    }
}

fn to_format(format: TextureFormat) -> Format {
    match format {
        TextureFormat::Rgba8Srgb => Format::Rgba8Srgb,
        TextureFormat::Rgba8Unorm => Format::Rgba8Unorm,
        TextureFormat::Rgba16Float => Format::Rgba16Float,
        TextureFormat::Rgba32Float => Format::Rgba32Float,
    }
}

/// The interleaved layout `geometry::pack_mesh` writes.
const STATIC_ATTRIBUTES: [VertexAttr; 7] = [
    VertexAttr {
        location: 0,
        format: VertexFormat::Float32x3,
        offset: 0,
    },
    VertexAttr {
        location: 1,
        format: VertexFormat::Float32x3,
        offset: 12,
    },
    VertexAttr {
        location: 2,
        format: VertexFormat::Float32x4,
        offset: 24,
    },
    VertexAttr {
        location: 3,
        format: VertexFormat::Float32x2,
        offset: 40,
    },
    VertexAttr {
        location: 4,
        format: VertexFormat::Float32x2,
        offset: 48,
    },
    VertexAttr {
        location: 5,
        format: VertexFormat::Float32x4,
        offset: 56,
    },
    VertexAttr {
        location: 6,
        format: VertexFormat::Float32x3,
        offset: 72,
    },
];
/// The skinned layout: the static one plus joints and weights.
const SKINNED_ATTRIBUTES: [VertexAttr; 9] = [
    STATIC_ATTRIBUTES[0],
    STATIC_ATTRIBUTES[1],
    STATIC_ATTRIBUTES[2],
    STATIC_ATTRIBUTES[3],
    STATIC_ATTRIBUTES[4],
    STATIC_ATTRIBUTES[5],
    STATIC_ATTRIBUTES[6],
    VertexAttr {
        location: 7,
        format: VertexFormat::Uint16x4,
        offset: 84,
    },
    VertexAttr {
        location: 8,
        format: VertexFormat::Float32x4,
        offset: 92,
    },
];
/// One debug line per instance.
const LINE_ATTRIBUTES: [VertexAttr; 3] = [
    VertexAttr {
        location: 0,
        format: VertexFormat::Float32x4,
        offset: 0,
    },
    VertexAttr {
        location: 1,
        format: VertexFormat::Float32x4,
        offset: 16,
    },
    VertexAttr {
        location: 2,
        format: VertexFormat::Float32x4,
        offset: 32,
    },
];
/// One billboard per instance.
const BILLBOARD_ATTRIBUTES: [VertexAttr; 5] = [
    VertexAttr {
        location: 0,
        format: VertexFormat::Float32x4,
        offset: 0,
    },
    VertexAttr {
        location: 1,
        format: VertexFormat::Float32x4,
        offset: 16,
    },
    VertexAttr {
        location: 2,
        format: VertexFormat::Float32x4,
        offset: 32,
    },
    VertexAttr {
        location: 3,
        format: VertexFormat::Float32x4,
        offset: 48,
    },
    VertexAttr {
        location: 4,
        format: VertexFormat::Float32x4,
        offset: 64,
    },
];
/// Bytes of one billboard instance record.
pub(crate) const BILLBOARD_RECORD_BYTES: u32 = 80;

fn create_scene_images(
    device: &Device,
    layouts: &Layouts,
    sampler: &Sampler,
    extent: Extent,
    generation: u32,
) -> Result<SceneImages, RenderError> {
    let color = device.create_image(&ImageDesc::render_target(HDR_FORMAT, extent))?;
    let depth = device.create_image(&ImageDesc::render_target(DEPTH_FORMAT, extent))?;
    let normals = device.create_image(&ImageDesc::render_target(NORMAL_FORMAT, extent))?;
    let resolve_group =
        device.create_bind_group(&layouts.single, &[BindEntry::image(0, &color, sampler)])?;
    Ok(SceneImages {
        color,
        depth,
        normals,
        extent,
        resolve_group,
        generation,
    })
}

fn create_fixed_pipelines(
    device: &Device,
    layouts: &Layouts,
    output: Format,
) -> Result<FixedPipelines, RenderError> {
    let sets = [&layouts.scene, &layouts.textures, &layouts.lighting];
    let sky = |depth: DepthStencilState, writes: ColorWrites| {
        device.create_graphics_pipeline(
            &GraphicsPipelineDesc::new(spv::FULLSCREEN_VS, spv::SKY_FS)
                .bind_groups(&sets)
                .push_constants(SCENE_PUSH_BYTES)
                .color_targets(&[ColorTargetState::opaque(HDR_FORMAT).writes(writes)])
                .depth(depth),
        )
    };
    let single = [&layouts.single];
    let resolve = |format: Format| {
        device.create_graphics_pipeline(
            &GraphicsPipelineDesc::new(spv::FULLSCREEN_VS, spv::RESOLVE_FS)
                .bind_groups(&single)
                .push_constants(RESOLVE_PUSH_BYTES)
                .color_targets(&[ColorTargetState::opaque(format)]),
        )
    };
    let line_layout = [VertexLayout {
        stride: crate::debug::LINE_RECORD_BYTES,
        step: StepMode::Instance,
        attributes: &LINE_ATTRIBUTES,
    }];
    let lines = |format: Format, tested: bool| {
        let targets = [ColorTargetState::blended(format, BlendState::PREMULTIPLIED)];
        let desc = GraphicsPipelineDesc::new(spv::LINE_VS, spv::LINE_FS)
            .vertex_layouts(&line_layout)
            .push_constants(OVERLAY_PUSH_BYTES)
            .color_targets(&targets);
        let desc = if tested {
            desc.depth(DepthStencilState::read_only(DEPTH_FORMAT))
        } else {
            desc
        };
        device.create_graphics_pipeline(&desc)
    };
    let billboard_layout = [VertexLayout {
        stride: BILLBOARD_RECORD_BYTES,
        step: StepMode::Instance,
        attributes: &BILLBOARD_ATTRIBUTES,
    }];
    // Overlay billboards only: the depth-tested ones are drawn in the
    // scene pass by `billboards_scene`.
    let billboards = |format: Format| {
        let targets = [ColorTargetState::blended(format, BlendState::PREMULTIPLIED)];
        device.create_graphics_pipeline(
            &GraphicsPipelineDesc::new(spv::BILLBOARD_VS, spv::BILLBOARD_FS)
                .vertex_layouts(&billboard_layout)
                .bind_groups(&single)
                .push_constants(OVERLAY_PUSH_BYTES)
                .color_targets(&targets),
        )
    };
    Ok(FixedPipelines {
        sky: sky(DepthStencilState::read_only(DEPTH_FORMAT), ColorWrites::ALL)?,
        sky_clear: sky(
            DepthStencilState::new(DEPTH_FORMAT).compare(Compare::Always),
            ColorWrites::ALL,
        )?,
        depth_clear: sky(
            DepthStencilState::new(DEPTH_FORMAT).compare(Compare::Always),
            ColorWrites::NONE,
        )?,
        prepass_clear: device.create_graphics_pipeline(
            &GraphicsPipelineDesc::new(spv::FULLSCREEN_VS, spv::CLEAR_FS)
                .color_targets(&[ColorTargetState::opaque(NORMAL_FORMAT)])
                .depth(DepthStencilState::new(DEPTH_FORMAT).compare(Compare::Always)),
        )?,
        resolve_output: resolve(output)?,
        resolve_target: resolve(TARGET_FORMAT)?,
        lines_scene: lines(HDR_FORMAT, true)?,
        lines_output: lines(output, false)?,
        lines_target: lines(TARGET_FORMAT, false)?,
        billboards_scene: {
            let targets = [ColorTargetState::blended(
                HDR_FORMAT,
                BlendState::PREMULTIPLIED,
            )];
            let groups = [&layouts.scene, &layouts.single, &layouts.lighting];
            device.create_graphics_pipeline(
                &GraphicsPipelineDesc::new(spv::BILLBOARD_SCENE_VS, spv::BILLBOARD_SCENE_FS)
                    .vertex_layouts(&billboard_layout)
                    .bind_groups(&groups)
                    .push_constants(SCENE_PUSH_BYTES)
                    .color_targets(&targets)
                    .depth(DepthStencilState::read_only(DEPTH_FORMAT)),
            )?
        },
        billboards_output: billboards(output)?,
        billboards_target: billboards(TARGET_FORMAT)?,
    })
}

impl Renderer {
    /// The depth format of the scene passes; an extension's opaque and
    /// transparent pipelines declare their depth state over it.
    pub const DEPTH_FORMAT: Format = DEPTH_FORMAT;

    /// Builds a renderer on `device`: layouts, pipelines, shadow maps and
    /// the built-in textures and material.
    ///
    /// # Errors
    ///
    /// Any refusal by the device while creating those resources.
    #[expect(
        clippy::too_many_lines,
        reason = "every long-lived resource, created once"
    )]
    pub fn new(device: &Device, desc: &RendererDesc) -> Result<Self, RenderError> {
        // Every size is bounded here, so no later arithmetic on them can
        // overflow and no loop over them can run away.
        let largest = device.limits().max_image_dimension.max(256);
        let max_local_shadows = desc.max_local_shadows.clamp(1, MAX_LOCAL_SHADOWS);
        // Enough tiles for every chosen light to be a point light (six faces).
        let mut local_tiles = 1;
        while local_tiles * local_tiles < max_local_shadows * 6 {
            local_tiles += 1;
        }
        let desc = RendererDesc {
            shadow_map_size: desc.shadow_map_size.clamp(64, 8192).min(largest / 2),
            local_shadow_size: desc
                .local_shadow_size
                .clamp(32, 4096)
                .min((largest / local_tiles).max(16)),
            max_local_shadows,
            max_joints: desc.max_joints.max(1),
            anisotropy: if desc.anisotropy.is_finite() {
                desc.anisotropy.clamp(1.0, 16.0)
            } else {
                1.0
            },
            ..*desc
        };
        let material_buffer =
            device.create_static_buffer(&[0; INITIAL_MATERIALS * MATERIAL_RECORD_BYTES])?;
        let layouts = Layouts {
            scene: device.create_bind_group_layout(&[
                LayoutEntry::storage(0, Stages::BOTH),
                LayoutEntry::storage(1, Stages::BOTH),
                LayoutEntry::storage(2, Stages::BOTH),
                LayoutEntry::storage(3, Stages::BOTH),
                LayoutEntry::storage(4, Stages::VERTEX),
                LayoutEntry::storage(5, Stages::BOTH),
            ])?,
            textures: device.create_bind_group_layout(&[
                LayoutEntry::sampled(0, Stages::FRAGMENT),
                LayoutEntry::sampled(1, Stages::FRAGMENT),
                LayoutEntry::sampled(2, Stages::FRAGMENT),
                LayoutEntry::sampled(3, Stages::FRAGMENT),
                LayoutEntry::sampled(4, Stages::FRAGMENT),
            ])?,
            lighting: device.create_bind_group_layout(&[
                LayoutEntry::storage(0, Stages::FRAGMENT),
                LayoutEntry::storage(1, Stages::FRAGMENT),
                LayoutEntry::storage(2, Stages::FRAGMENT),
                LayoutEntry::storage(3, Stages::FRAGMENT),
                LayoutEntry::storage(4, Stages::FRAGMENT),
                LayoutEntry::sampled(5, Stages::FRAGMENT),
                LayoutEntry::sampled(6, Stages::FRAGMENT),
                LayoutEntry::sampled(7, Stages::FRAGMENT),
                LayoutEntry::sampled(8, Stages::FRAGMENT),
            ])?,
            single: device
                .create_bind_group_layout(&[LayoutEntry::sampled(0, Stages::FRAGMENT)])?,
        };
        let fixed = create_fixed_pipelines(device, &layouts, desc.output_format)?;
        let streams = Streams {
            passes: device.create_stream(16 * 1024)?,
            instances: device.create_stream(256 * 1024)?,
            draw_indices: device.create_stream(64 * 1024)?,
            joints: device.create_stream(64 * 1024)?,
            globals: device.create_stream(8 * 1024)?,
            lights: device.create_stream(64 * 1024)?,
            cells: device.create_stream(64 * 1024)?,
            indices: device.create_stream(64 * 1024)?,
            shadow_views: device.create_stream(8 * 1024)?,
            lines: device.create_stream(64 * 1024)?,
            billboards: device.create_stream(16 * 1024)?,
            materials: device.create_stream(16 * 1024)?,
        };
        let shadow_sampler = device.create_sampler_with(&SamplerInfo::shadow())?;
        let clamp_sampler =
            device.create_sampler_with(&SamplerInfo::linear().wrap(Wrap::ClampToEdge))?;
        let panorama_sampler = device.create_sampler_with(&SamplerInfo::linear().wrap_uvw(
            Wrap::Repeat,
            Wrap::ClampToEdge,
            Wrap::ClampToEdge,
        ))?;
        let sun_size = desc.shadow_map_size * 2;
        let sun_shadow_map = device.create_image(&ImageDesc::render_target(
            DEPTH_FORMAT,
            Extent {
                width: sun_size,
                height: sun_size,
            },
        ))?;
        let local_size = desc.local_shadow_size * local_tiles;
        let local_shadow_map = device.create_image(&ImageDesc::render_target(
            DEPTH_FORMAT,
            Extent {
                width: local_size,
                height: local_size,
            },
        ))?;

        let mut renderer = Self {
            device: device.clone(),
            desc,
            layouts,
            meshes: Pool::new(),
            textures: Pool::new(),
            samplers: Pool::new(),
            materials: Pool::new(),
            targets: Pool::new(),
            material_bytes: vec![0; INITIAL_MATERIALS * MATERIAL_RECORD_BYTES],
            material_buffer,
            material_pending: Vec::new(),
            material_override: Vec::new(),
            material_changed: Vec::new(),
            material_frame: 0,
            material_table_writes: 0,
            material_table_bytes: 0,
            pending_repairs: 0,
            billboard_groups: Vec::new(),
            pipelines: Vec::new(),
            fixed,
            streams,
            shadow_sampler,
            clamp_sampler,
            panorama_sampler,
            sun_shadow_map,
            local_shadow_map,
            local_tiles,
            output_scene: None,
            next_generation: 1,
            shadow_maps_ready: false,
            ready_targets: Vec::new(),
            post: None,
            post_stale: true,
            post_normals: false,
            previous_view_projection: None,
            scene_group: None,
            lighting_group: None,
            lighting_sky: (TextureHandle::INVALID, TextureHandle::INVALID),
            draw_lists: Vec::new(),
            clusters: LightClusters::new(),
            scratch: Scratch::default(),
            stats: FrameStats::default(),
            white: TextureHandle::INVALID,
            black: TextureHandle::INVALID,
            flat_normal: TextureHandle::INVALID,
            black_cube: TextureHandle::INVALID,
            default_sampler: SamplerHandle::INVALID,
            default_material: MaterialHandle::INVALID,
        };
        let anisotropy = renderer.desc.anisotropy;
        renderer.default_sampler = renderer.create_sampler(&SamplerDesc {
            anisotropy,
            ..SamplerDesc::linear_repeat()
        })?;
        let pixel = |rgba: &'static [u8]| TextureDesc {
            width: 1,
            height: 1,
            format: TextureFormat::Rgba8Unorm,
            mips: Mips::None,
            pixels: rgba,
        };
        renderer.white = renderer.create_texture(&pixel(&[255, 255, 255, 255]))?;
        renderer.black = renderer.create_texture(&pixel(&[0, 0, 0, 255]))?;
        renderer.flat_normal = renderer.create_texture(&pixel(&[128, 128, 255, 255]))?;
        let face: &[u8] = &[0, 0, 0, 255];
        renderer.black_cube = renderer.create_cube_texture(&CubeTextureDesc {
            size: 1,
            format: TextureFormat::Rgba8Unorm,
            mips: Mips::None,
            faces: [face; 6],
        })?;
        renderer.default_material = renderer.create_material(&Material::default())?;
        Ok(renderer)
    }

    /// The limits and sizes the renderer was created with.
    #[must_use]
    pub fn desc(&self) -> &RendererDesc {
        &self.desc
    }

    /// Uploads a mesh with the default [`MeshOptions`]. Whether it is
    /// skinned follows from the data carrying joints and weights; streams
    /// it lacks are filled in.
    ///
    /// # Errors
    ///
    /// [`RenderError::Mesh`] when the data breaks its own rules or is
    /// empty, [`RenderError::InvalidMesh`] when a position is not a finite
    /// number, [`RenderError::TooManyJoints`] when it names more joints
    /// than the renderer allows, or a device refusal. Normals, tangents,
    /// coordinates, colours and weights that are not finite are replaced
    /// by the values a mesh without that stream would get.
    pub fn create_mesh(&mut self, data: &MeshData) -> Result<MeshHandle, RenderError> {
        self.create_mesh_with(data, &MeshOptions::default())
    }

    /// Uploads a mesh, choosing how it is prepared.
    ///
    /// # Errors
    ///
    /// As [`create_mesh`](Self::create_mesh).
    pub fn create_mesh_with(
        &mut self,
        data: &MeshData,
        options: &MeshOptions,
    ) -> Result<MeshHandle, RenderError> {
        if data
            .positions
            .iter()
            .any(|position| position.iter().any(|value| !value.is_finite()))
        {
            return Err(RenderError::InvalidMesh(
                "a vertex position is not a finite number",
            ));
        }
        let packed = pack_mesh(data, *options)?;
        if packed.joint_count > self.desc.max_joints {
            return Err(RenderError::TooManyJoints {
                found: packed.joint_count,
                max: self.desc.max_joints,
            });
        }
        // Small meshes take 16-bit indices: half the index memory.
        let vertex_count = packed.vertices.len() / packed.stride as usize;
        let mesh = if vertex_count <= usize::from(u16::MAX) + 1 {
            let narrow: Vec<u16> = packed
                .indices
                .iter()
                .map(|&index| u16::try_from(index).unwrap_or(u16::MAX))
                .collect();
            self.device.create_mesh(&MeshDesc::with_u16_indices(
                &packed.vertices,
                packed.stride,
                &narrow,
            ))?
        } else {
            self.device.create_mesh(
                &MeshDesc::new(&packed.vertices, packed.stride, &packed.indices).device_local(),
            )?
        };
        let (index, generation) = self.meshes.insert(GpuMesh {
            mesh,
            skinned: packed.skinned,
            bounds: packed.bounds,
            submeshes: packed.submeshes,
            joint_count: packed.joint_count,
        });
        Ok(MeshHandle::from_parts(index, generation))
    }

    /// Frees a mesh. Returns whether the handle named one.
    pub fn destroy_mesh(&mut self, mesh: MeshHandle) -> bool {
        self.meshes
            .remove(mesh.index(), mesh.generation())
            .is_some()
    }

    /// The mesh's bounds in its own space.
    #[must_use]
    pub fn mesh_bounds(&self, mesh: MeshHandle) -> Option<Aabb3> {
        self.meshes
            .get(mesh.index(), mesh.generation())
            .map(|mesh| mesh.bounds)
    }

    /// The mesh's material runs; empty for a handle that names nothing.
    #[must_use]
    pub fn mesh_submeshes(&self, mesh: MeshHandle) -> &[Submesh] {
        self.meshes
            .get(mesh.index(), mesh.generation())
            .map_or(&[], |mesh| mesh.submeshes.as_slice())
    }

    /// Uploads a two-dimensional texture.
    ///
    /// # Errors
    ///
    /// [`RenderError::InvalidTexture`] when a dimension is zero or the
    /// byte count does not match the size, format and mip levels; or a
    /// device refusal.
    pub fn create_texture(&mut self, desc: &TextureDesc<'_>) -> Result<TextureHandle, RenderError> {
        let image = self.upload_image(
            desc.width,
            desc.height,
            desc.format,
            desc.mips,
            &[desc.pixels],
            false,
        )?;
        let sampler = self
            .samplers
            .get(
                self.default_sampler.index(),
                self.default_sampler.generation(),
            )
            .ok_or(RenderError::InvalidHandle("sampler"))?;
        let group = self.device.create_bind_group(
            &self.layouts.single,
            &[BindEntry::image(0, &image, sampler)],
        )?;
        let (index, generation) = self.textures.insert(GpuTexture {
            image,
            cube: false,
            group: Some(group),
        });
        Ok(TextureHandle::from_parts(index, generation))
    }

    /// Uploads a cube texture, for a skybox.
    ///
    /// # Errors
    ///
    /// As [`create_texture`](Self::create_texture), per face.
    pub fn create_cube_texture(
        &mut self,
        desc: &CubeTextureDesc<'_>,
    ) -> Result<TextureHandle, RenderError> {
        let image = self.upload_image(
            desc.size,
            desc.size,
            desc.format,
            desc.mips,
            &desc.faces,
            true,
        )?;
        let (index, generation) = self.textures.insert(GpuTexture {
            image,
            cube: true,
            group: None,
        });
        Ok(TextureHandle::from_parts(index, generation))
    }

    /// Creates an image and fills every layer from `layers`.
    fn upload_image(
        &self,
        width: u32,
        height: u32,
        format: TextureFormat,
        mips: Mips,
        layers: &[&[u8]],
        cube: bool,
    ) -> Result<Image, RenderError> {
        if width == 0 || height == 0 {
            return Err(RenderError::InvalidTexture("a dimension is zero"));
        }
        let full = full_mip_count(width, height);
        let (levels, provided) = match mips {
            Mips::None => (1, 1),
            Mips::Generate => (full, 1),
            Mips::Provided(count) => {
                if count == 0 || count > full {
                    return Err(RenderError::InvalidTexture(
                        "the mip level count does not fit the size",
                    ));
                }
                (count, count)
            }
        };
        let texel = format.bytes_per_texel();
        // Checked: a size whose byte count does not fit is refused rather
        // than wrapped into one that an empty slice would satisfy.
        let level_size = |level: u32| {
            ((width >> level).max(1) as usize)
                .checked_mul((height >> level).max(1) as usize)
                .and_then(|texels| texels.checked_mul(texel))
        };
        let mut expected = Some(0_usize);
        for level in 0..provided {
            expected = expected
                .zip(level_size(level))
                .and_then(|(sum, size)| sum.checked_add(size));
        }
        let Some(expected) = expected else {
            return Err(RenderError::InvalidTexture(
                "the size is too large to address",
            ));
        };
        let level_bytes = |level: u32| level_size(level).unwrap_or(0);
        if layers.iter().any(|layer| layer.len() != expected) {
            return Err(RenderError::InvalidTexture(
                "the byte count does not match the size, format and mip levels",
            ));
        }
        let desc = ImageDesc::texture(to_format(format), Extent { width, height }).mips(levels);
        let desc = if cube { desc.cube() } else { desc };
        let image = self.device.create_image(&desc)?;
        for (layer, bytes) in layers.iter().enumerate() {
            let layer = u32::try_from(layer).unwrap_or(0);
            let mut offset = 0;
            for level in 0..provided {
                let size = level_bytes(level);
                image.write(
                    ImageRegion::level(&image, level, layer),
                    &bytes[offset..offset + size],
                )?;
                offset += size;
            }
        }
        if levels > provided {
            image.generate_mips()?;
        }
        Ok(image)
    }

    /// Frees a texture. Materials already built with it keep it alive
    /// until they are changed or destroyed. Returns whether the handle
    /// named one.
    pub fn destroy_texture(&mut self, texture: TextureHandle) -> bool {
        self.billboard_groups
            .retain(|(have, _, _)| *have != texture);
        self.textures
            .remove(texture.index(), texture.generation())
            .is_some()
    }

    /// Creates a sampler.
    ///
    /// # Errors
    ///
    /// A device refusal.
    pub fn create_sampler(&mut self, desc: &SamplerDesc) -> Result<SamplerHandle, RenderError> {
        let info = SamplerInfo::linear()
            .filters(
                to_filter(desc.min),
                to_filter(desc.mag),
                to_filter(desc.mip),
            )
            .wrap_uvw(
                to_wrap(desc.address_u),
                to_wrap(desc.address_v),
                Wrap::Repeat,
            )
            .anisotropy(desc.anisotropy.max(1.0));
        let sampler = self.device.create_sampler_with(&info)?;
        let (index, generation) = self.samplers.insert(sampler);
        Ok(SamplerHandle::from_parts(index, generation))
    }

    /// Frees a sampler. Returns whether the handle named one.
    pub fn destroy_sampler(&mut self, sampler: SamplerHandle) -> bool {
        self.billboard_groups
            .retain(|(_, have, _)| *have != sampler);
        self.samplers
            .remove(sampler.index(), sampler.generation())
            .is_some()
    }

    /// The image behind a 2D texture handle, or the fallback when the
    /// material names none.
    fn material_image(
        &self,
        texture: Option<TextureHandle>,
        fallback: TextureHandle,
    ) -> Result<&Image, RenderError> {
        let handle = texture.unwrap_or(fallback);
        match self.textures.get(handle.index(), handle.generation()) {
            Some(texture) if !texture.cube => Ok(&texture.image),
            _ => Err(RenderError::InvalidHandle("texture")),
        }
    }

    /// Builds the texture bind group of a material.
    fn material_group(&self, material: &Material) -> Result<BindGroup, RenderError> {
        let sampler_handle = material.sampler.unwrap_or(self.default_sampler);
        let sampler = self
            .samplers
            .get(sampler_handle.index(), sampler_handle.generation())
            .ok_or(RenderError::InvalidHandle("sampler"))?;
        let group = self.device.create_bind_group(
            &self.layouts.textures,
            &[
                BindEntry::image(
                    0,
                    self.material_image(material.base_color_texture, self.white)?,
                    sampler,
                ),
                BindEntry::image(
                    1,
                    self.material_image(material.metallic_roughness_texture, self.white)?,
                    sampler,
                ),
                BindEntry::image(
                    2,
                    self.material_image(material.normal_texture, self.flat_normal)?,
                    sampler,
                ),
                BindEntry::image(
                    3,
                    self.material_image(material.occlusion_texture, self.white)?,
                    sampler,
                ),
                BindEntry::image(
                    4,
                    self.material_image(material.emissive_texture, self.white)?,
                    sampler,
                ),
            ],
        )?;
        Ok(group)
    }

    /// Rewrites the packed record of material slot `index`. A record that
    /// changed is marked stale in the table: frames read it from their
    /// own stream until it is folded in.
    fn pack_material(&mut self, index: u32, material: &Material) {
        let at = index as usize * MATERIAL_RECORD_BYTES;
        if self.material_bytes.len() < at + MATERIAL_RECORD_BYTES {
            self.material_bytes.resize(at + MATERIAL_RECORD_BYTES, 0);
        }
        let mut record = [0_u8; MATERIAL_RECORD_BYTES];
        self.pending_repairs = self
            .pending_repairs
            .saturating_add(material.pack(&mut record));
        let Some(slot) = self.material_bytes.get_mut(at..at + MATERIAL_RECORD_BYTES) else {
            return;
        };
        if slot == record {
            return;
        }
        slot.copy_from_slice(&record);
        let slot = index as usize;
        if self.material_override.len() <= slot {
            self.material_override.resize(slot + 1, NOT_PENDING);
            self.material_changed.resize(slot + 1, 0);
        }
        if self.material_override[slot] == NOT_PENDING {
            self.material_override[slot] =
                u32::try_from(self.material_pending.len()).unwrap_or(NOT_PENDING - 1);
            self.material_pending.push(index);
        }
        self.material_changed[slot] = self.material_frame;
    }

    /// Forgets every stale mark: the table holds every current record.
    fn settle_all_materials(&mut self) {
        for &slot in &self.material_pending {
            if let Some(mark) = self.material_override.get_mut(slot as usize) {
                *mark = NOT_PENDING;
            }
        }
        self.material_pending.clear();
    }

    /// Prepares this frame's material records. Returns whether the table
    /// was replaced by a larger one, which bind groups must follow.
    ///
    /// Changed records go into the frame's own stream, which costs no
    /// wait. The table itself is written only when it must grow, or when
    /// changed records have stayed unchanged for [`SETTLE_FRAMES`] frames:
    /// one write then folds every stale record in. With `device_idle` (an
    /// offscreen frame, which waits for the device anyway) one settled
    /// record is enough; otherwise at least [`FOLD_SETTLED_RECORDS`] must
    /// have settled, so the wait is paid once for many changes. A material
    /// animated every frame never settles, so it never causes a write.
    pub(crate) fn flush_materials(&mut self, device_idle: bool) -> Result<bool, RenderError> {
        self.material_frame = self.material_frame.wrapping_add(1);
        let mut replaced = false;
        if self.material_bytes.len() > self.material_buffer.len() {
            // Grown past the device buffer: a new one of twice the need.
            let mut capacity = self.material_buffer.len().max(MATERIAL_RECORD_BYTES);
            while capacity < self.material_bytes.len() {
                capacity = capacity.saturating_mul(2);
            }
            self.material_bytes.resize(capacity, 0);
            self.material_buffer = self.device.create_static_buffer(&self.material_bytes)?;
            self.material_table_writes = self.material_table_writes.wrapping_add(1);
            self.material_table_bytes += self.material_bytes.len() as u64;
            self.settle_all_materials();
            replaced = true;
        } else {
            let frame = self.material_frame;
            let changed = &self.material_changed;
            let settled = self
                .material_pending
                .iter()
                .filter(|&&slot| {
                    changed
                        .get(slot as usize)
                        .is_some_and(|&at| frame.wrapping_sub(at) >= SETTLE_FRAMES)
                })
                .count();
            if settled > 0 && (device_idle || settled >= FOLD_SETTLED_RECORDS) {
                let first = self.material_pending.iter().copied().min().unwrap_or(0) as usize;
                let end = self.material_pending.iter().copied().max().unwrap_or(0) as usize + 1;
                let range = first * MATERIAL_RECORD_BYTES..end * MATERIAL_RECORD_BYTES;
                if let Some(bytes) = self.material_bytes.get(range.clone()) {
                    self.material_buffer.update(range.start, bytes)?;
                    self.material_table_writes = self.material_table_writes.wrapping_add(1);
                    self.material_table_bytes += bytes.len() as u64;
                    self.settle_all_materials();
                }
            }
        }
        let stream = &mut self.streams.materials;
        stream.clear();
        for &slot in &self.material_pending {
            let at = slot as usize * MATERIAL_RECORD_BYTES;
            if let Some(record) = self.material_bytes.get(at..at + MATERIAL_RECORD_BYTES) {
                stream.push(record);
            }
        }
        Ok(replaced)
    }

    /// The material index an instance record carries for slot `index`:
    /// the slot itself, or its place in the frame's stream with
    /// [`MATERIAL_OVERRIDE_BIT`] set while its table record is stale.
    pub(crate) fn material_reference(&self, index: u32) -> u32 {
        match self.material_override.get(index as usize) {
            Some(&place) if place != NOT_PENDING => MATERIAL_OVERRIDE_BIT | place,
            _ => index,
        }
    }

    /// A number for a new set of scene images, never handed out before.
    fn take_generation(&mut self) -> u32 {
        let generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        generation
    }

    /// The bind group showing `texture` through a billboard's own `sampler`.
    pub(crate) fn billboard_group(
        &self,
        texture: TextureHandle,
        sampler: SamplerHandle,
    ) -> Option<&BindGroup> {
        self.billboard_groups
            .iter()
            .find(|(have_texture, have_sampler, _)| {
                *have_texture == texture && *have_sampler == sampler
            })
            .map(|(_, _, group)| group)
    }

    /// Builds the bind group for a billboard's own sampler on first use.
    pub(crate) fn ensure_billboard_group(
        &mut self,
        texture: TextureHandle,
        sampler: SamplerHandle,
    ) -> Result<(), RenderError> {
        if self.billboard_group(texture, sampler).is_some() {
            return Ok(());
        }
        let (Some(image), Some(gpu_sampler)) = (
            self.textures
                .get(texture.index(), texture.generation())
                .filter(|texture| !texture.cube),
            self.samplers.get(sampler.index(), sampler.generation()),
        ) else {
            return Ok(());
        };
        let group = self.device.create_bind_group(
            &self.layouts.single,
            &[BindEntry::image(0, &image.image, gpu_sampler)],
        )?;
        self.billboard_groups.push((texture, sampler, group));
        Ok(())
    }

    /// Creates a material.
    ///
    /// Its numbers are made safe as they are stored: a value that is not
    /// finite or lies outside its range is replaced by the nearest bound
    /// (its default when it is not a number), and the count is added to
    /// the next frame's [`FrameStats::values_sanitized`].
    ///
    /// # Errors
    ///
    /// [`RenderError::InvalidHandle`] when it names a texture or sampler
    /// that does not exist (or a cube texture), or a device refusal.
    pub fn create_material(&mut self, material: &Material) -> Result<MaterialHandle, RenderError> {
        let textures = self.material_group(material)?;
        let (index, generation) = self.materials.insert(GpuMaterial {
            desc: *material,
            textures,
        });
        self.pack_material(index, material);
        Ok(MaterialHandle::from_parts(index, generation))
    }

    /// Replaces a material's description. Changing numbers is cheap and
    /// fine to do every frame: the new record travels with the next frame
    /// (256 bytes in its upload) and never waits for frames in flight.
    /// Changing which textures or sampler it names rebuilds its bindings.
    ///
    /// # Errors
    ///
    /// As [`create_material`](Self::create_material), or
    /// [`RenderError::InvalidHandle`] for a stale material handle.
    pub fn set_material(
        &mut self,
        handle: MaterialHandle,
        material: &Material,
    ) -> Result<(), RenderError> {
        let current = self
            .materials
            .get(handle.index(), handle.generation())
            .ok_or(RenderError::InvalidHandle("material"))?;
        let same_bindings = current.desc.base_color_texture == material.base_color_texture
            && current.desc.metallic_roughness_texture == material.metallic_roughness_texture
            && current.desc.normal_texture == material.normal_texture
            && current.desc.occlusion_texture == material.occlusion_texture
            && current.desc.emissive_texture == material.emissive_texture
            && current.desc.sampler == material.sampler;
        let rebuilt = if same_bindings {
            None
        } else {
            Some(self.material_group(material)?)
        };
        if let Some(slot) = self.materials.get_mut(handle.index(), handle.generation()) {
            slot.desc = *material;
            if let Some(group) = rebuilt {
                slot.textures = group;
            }
        }
        self.pack_material(handle.index(), material);
        Ok(())
    }

    /// The description a material was last given.
    #[must_use]
    pub fn material(&self, handle: MaterialHandle) -> Option<&Material> {
        self.materials
            .get(handle.index(), handle.generation())
            .map(|material| &material.desc)
    }

    /// Frees a material. Returns whether the handle named one. The
    /// [`default_material`](Self::default_material) belongs to the
    /// renderer, which draws the sky through its bindings, and is kept.
    pub fn destroy_material(&mut self, handle: MaterialHandle) -> bool {
        if handle == self.default_material {
            return false;
        }
        self.materials
            .remove(handle.index(), handle.generation())
            .is_some()
    }

    /// Creates an offscreen target a view can render into. Its picture is
    /// available as [`render_target_texture`](Self::render_target_texture)
    /// to any material or billboard drawn by a later view or frame.
    ///
    /// # Errors
    ///
    /// [`RenderError::InvalidTexture`] for a zero size, or a device refusal.
    pub fn create_render_target(
        &mut self,
        width: u32,
        height: u32,
    ) -> Result<RenderTargetHandle, RenderError> {
        if width == 0 || height == 0 {
            return Err(RenderError::InvalidTexture("a dimension is zero"));
        }
        let extent = Extent { width, height };
        let generation = self.take_generation();
        let scene = create_scene_images(
            &self.device,
            &self.layouts,
            &self.clamp_sampler,
            extent,
            generation,
        )?;
        let output = self
            .device
            .create_image(&ImageDesc::render_target(TARGET_FORMAT, extent))?;
        let sampler = self
            .samplers
            .get(
                self.default_sampler.index(),
                self.default_sampler.generation(),
            )
            .ok_or(RenderError::InvalidHandle("sampler"))?;
        let group = self.device.create_bind_group(
            &self.layouts.single,
            &[BindEntry::image(0, &output, sampler)],
        )?;
        let (texture_index, texture_generation) = self.textures.insert(GpuTexture {
            image: output.clone(),
            cube: false,
            group: Some(group),
        });
        let texture = TextureHandle::from_parts(texture_index, texture_generation);
        let (index, generation) = self.targets.insert(GpuTarget {
            scene,
            output,
            texture,
            generation: 0,
        });
        if let Some(target) = self.targets.get_mut(index, generation) {
            target.generation = generation;
        }
        Ok(RenderTargetHandle::from_parts(index, generation))
    }

    /// The texture a render target's views resolve into.
    #[must_use]
    pub fn render_target_texture(&self, target: RenderTargetHandle) -> Option<TextureHandle> {
        self.targets
            .get(target.index(), target.generation())
            .map(|target| target.texture)
    }

    /// Frees a render target and its texture. Returns whether the handle
    /// named one.
    pub fn destroy_render_target(&mut self, target: RenderTargetHandle) -> bool {
        match self.targets.remove(target.index(), target.generation()) {
            Some(removed) => {
                self.ready_targets
                    .retain(|&ready| ready != (target.index(), target.generation()));
                self.textures
                    .remove(removed.texture.index(), removed.texture.generation());
                // Billboard bindings of the target's picture would keep
                // its image alive.
                self.billboard_groups
                    .retain(|(texture, _, _)| *texture != removed.texture);
                true
            }
            None => false,
        }
    }

    /// A 1×1 opaque white texture.
    #[must_use]
    pub fn white_texture(&self) -> TextureHandle {
        self.white
    }

    /// A 1×1 opaque black texture.
    #[must_use]
    pub fn black_texture(&self) -> TextureHandle {
        self.black
    }

    /// A 1×1 normal map pointing straight out of the surface.
    #[must_use]
    pub fn flat_normal_texture(&self) -> TextureHandle {
        self.flat_normal
    }

    /// The sampler materials use when they name none: trilinear, tiling.
    #[must_use]
    pub fn default_sampler(&self) -> SamplerHandle {
        self.default_sampler
    }

    /// A white, half-rough, non-metallic material.
    #[must_use]
    pub fn default_material(&self) -> MaterialHandle {
        self.default_material
    }

    /// The colour format an extension's pipeline must target in `phase`
    /// of a view that renders to the output target. Views into a render
    /// target use [`Renderer::TARGET_FORMAT`] for the overlay phase.
    #[must_use]
    pub fn phase_format(&self, phase: Phase) -> Format {
        match phase {
            Phase::Opaque | Phase::Transparent => HDR_FORMAT,
            Phase::Overlay => self.desc.output_format,
        }
    }

    /// The format of the image a render target's views resolve into.
    pub const TARGET_FORMAT: Format = TARGET_FORMAT;

    /// Counters of the last frame rendered.
    #[must_use]
    pub fn stats(&self) -> &FrameStats {
        &self.stats
    }

    /// The black cube bound when the sky is not a cube texture.
    pub(crate) fn black_cube(&self) -> TextureHandle {
        self.black_cube
    }

    /// The index of the pipeline for `key`, building it on first use.
    #[expect(clippy::too_many_lines, reason = "one arm per kind of pipeline")]
    pub(crate) fn pipeline_index(&mut self, key: PipelineKey) -> Result<usize, RenderError> {
        if let Some(index) = self.pipelines.iter().position(|(have, _)| *have == key) {
            return Ok(index);
        }
        // Each pipeline's layout names exactly the attributes its vertex
        // stage consumes: only the outline hull reads the outline normal
        // (location 6), and shadow casters read neither normals, tangents
        // nor the second coordinate set (1, 2, 4).
        let hull = key.kind == PipelineKind::Outline;
        let caster = matches!(key.kind, PipelineKind::Shadow | PipelineKind::ShadowMasked);
        let mut attributes = [STATIC_ATTRIBUTES[0]; 9];
        let mut attribute_count = 0;
        let source: &[VertexAttr] = if key.skinned {
            &SKINNED_ATTRIBUTES
        } else {
            &STATIC_ATTRIBUTES
        };
        for attribute in source {
            let unused = (attribute.location == 6 && !hull)
                || (caster && matches!(attribute.location, 1 | 2 | 4));
            if !unused {
                attributes[attribute_count] = *attribute;
                attribute_count += 1;
            }
        }
        let layout = [VertexLayout {
            stride: if key.skinned {
                SKINNED_STRIDE
            } else {
                STATIC_STRIDE
            },
            step: StepMode::Vertex,
            attributes: &attributes[..attribute_count],
        }];
        let vertex_layouts: &[VertexLayout<'_>] = &layout;
        let mesh_vs = if key.skinned {
            spv::MESH_SKINNED_VS
        } else {
            spv::MESH_STATIC_VS
        };
        let depth_vs = if key.skinned {
            spv::DEPTH_SKINNED_VS
        } else {
            spv::DEPTH_STATIC_VS
        };
        let outline_vs = if key.skinned {
            spv::OUTLINE_SKINNED_VS
        } else {
            spv::OUTLINE_STATIC_VS
        };
        let bias = f32::from_bits(key.bias);
        let bias = if bias.is_finite() { bias } else { 0.0 };
        let depth_state = |write: bool| {
            let state = if write {
                DepthStencilState::new(DEPTH_FORMAT)
            } else {
                DepthStencilState::read_only(DEPTH_FORMAT)
            };
            if bias == 0.0 {
                state
            } else {
                state.bias(bias, bias, 0.0)
            }
        };
        // The side that is drawn follows the winding the triangles reach
        // the screen with: a mirrored instance, or a mirrored view,
        // shows its outside through what the rasteriser calls the back.
        let surface_facing = if key.double_sided {
            Facing::Both
        } else if key.flipped {
            Facing::Back
        } else {
            Facing::Front
        };
        let hull_facing = if key.flipped {
            Facing::Front
        } else {
            Facing::Back
        };
        let scene_only = [&self.layouts.scene];
        let with_textures = [&self.layouts.scene, &self.layouts.textures];
        let all = [
            &self.layouts.scene,
            &self.layouts.textures,
            &self.layouts.lighting,
        ];
        let clamp = self.device.limits().depth_clamp;
        let pipeline = match key.kind {
            PipelineKind::Lit => {
                let target = if key.blended {
                    ColorTargetState::blended(HDR_FORMAT, BlendState::PREMULTIPLIED)
                } else {
                    ColorTargetState::opaque(HDR_FORMAT)
                };
                self.device.create_graphics_pipeline(
                    &GraphicsPipelineDesc::new(mesh_vs, spv::LIT_FS)
                        .vertex_layouts(vertex_layouts)
                        .bind_groups(&all)
                        .push_constants(SCENE_PUSH_BYTES)
                        .color_targets(&[target])
                        .depth(depth_state(!key.blended))
                        .facing(surface_facing),
                )?
            }
            PipelineKind::Outline => self.device.create_graphics_pipeline(
                &GraphicsPipelineDesc::new(outline_vs, spv::OUTLINE_FS)
                    .vertex_layouts(vertex_layouts)
                    .bind_groups(&all)
                    .push_constants(SCENE_PUSH_BYTES)
                    .color_targets(&[ColorTargetState::opaque(HDR_FORMAT)])
                    .depth(DepthStencilState::new(DEPTH_FORMAT))
                    .facing(hull_facing),
            )?,
            PipelineKind::Prepass => self.device.create_graphics_pipeline(
                &GraphicsPipelineDesc::new(mesh_vs, spv::PREPASS_FS)
                    .vertex_layouts(vertex_layouts)
                    .bind_groups(&with_textures)
                    .push_constants(SCENE_PUSH_BYTES)
                    .color_targets(&[ColorTargetState::opaque(NORMAL_FORMAT)])
                    .depth(depth_state(true))
                    .facing(surface_facing),
            )?,
            PipelineKind::Shadow => self.device.create_graphics_pipeline(
                &GraphicsPipelineDesc::depth_only(depth_vs)
                    .vertex_layouts(vertex_layouts)
                    .bind_groups(&scene_only)
                    .push_constants(SCENE_PUSH_BYTES)
                    .depth(DepthStencilState::new(DEPTH_FORMAT).clamp(clamp))
                    .facing(Facing::Both),
            )?,
            PipelineKind::ShadowMasked => self.device.create_graphics_pipeline(
                &GraphicsPipelineDesc::new(depth_vs, spv::DEPTH_FS)
                    .vertex_layouts(vertex_layouts)
                    .bind_groups(&with_textures)
                    .push_constants(SCENE_PUSH_BYTES)
                    .depth(DepthStencilState::new(DEPTH_FORMAT).clamp(clamp))
                    .facing(Facing::Both),
            )?,
        };
        self.pipelines.push((key, pipeline));
        Ok(self.pipelines.len() - 1)
    }

    /// The tone curve's number in the resolve shader.
    pub(crate) fn tonemap_code(tonemap: Tonemap) -> f32 {
        match tonemap {
            Tonemap::None => 0.0,
            Tonemap::Reinhard => 1.0,
            Tonemap::Aces => 2.0,
        }
    }

    /// Makes sure the output target's scene images exist at `extent`.
    pub(crate) fn ensure_output_scene(&mut self, extent: Extent) -> Result<(), RenderError> {
        let stale = self.output_scene.as_ref().is_none_or(|scene| {
            scene.extent.width != extent.width || scene.extent.height != extent.height
        });
        if stale {
            let generation = self.take_generation();
            self.output_scene = Some(create_scene_images(
                &self.device,
                &self.layouts,
                &self.clamp_sampler,
                extent,
                generation,
            )?);
            self.post_stale = true;
        }
        Ok(())
    }
}
