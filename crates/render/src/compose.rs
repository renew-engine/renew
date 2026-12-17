//! Turning one [`Frame`] into passes: make its numbers safe, resolve and
//! cull the draws, fill the per-frame streams, plan every draw, then
//! build the passes and submit them.
//!
//! The work runs in four steps so that nothing built early can point at a
//! buffer that later grows:
//!
//! 1. **Plan** — sanitise the frame (see [`crate::sanitize`]); walk views,
//!    lights and draws; write every byte the shaders will read into the
//!    streams; record each draw call as a small plain record.
//! 2. **Bind** — flush the streams (growing their buffers if needed) and
//!    make sure the bind groups point at the current buffers.
//! 3. **Build** — turn the records into device draws, calling extensions
//!    at their places in the order.
//! 4. **Submit** — compose the passes and hand the frame to the target.

use renew_math::{Aabb3, Mat4, Vec3, Vec4};
use renew_rhi::{
    BindEntry, BindGroup, BufferWrite, Color, ColorTarget, DepthTarget, Draw, DrawList, Extent,
    Format, FramePass, OffscreenTarget, ScissorRect, Target, TargetError, Viewport, bytes,
};

use crate::cluster::{CLUSTER_CELLS, ClusterLight};
use crate::debug::{DebugDepth, LINE_RECORD_BYTES};
use crate::error::RenderError;
use crate::extension::{
    BillboardRun, FrameWrites, Phase, PhaseItems, QueuedDraw, RenderExtension, SceneDepth,
    ViewContext,
};
use crate::frame::{
    Ambient, Billboard, BillboardBlend, DebugView, DirectionalLight, Draw as SceneDraw,
    Environment, FogMode, Frame, Light, Sky, View, ViewClear, ViewTarget,
};
use crate::handle::{Pool, SamplerHandle, TextureHandle};
use crate::renderer::{
    BILLBOARD_RECORD_BYTES, GpuTexture, PipelineKey, PipelineKind, Renderer, SceneImages,
};
use crate::sanitize::{self, MAX_DISTANCE, MAX_RADIANCE, Repairs};
use crate::shadow::{
    Cascade, CascadeSettings, MAX_CASCADES, atlas_tile_pixels, atlas_tile_transform, fit_cascades,
    point_shadow_matrices, spot_shadow_matrix,
};
use crate::stats::FrameStats;
use crate::xmath::{CullPlanes, ViewBasis, to_array, transform_aabb};

/// The instance record's marker for "no joint palette".
const NO_JOINTS: u32 = u32::MAX;
/// Floats in one pass record.
const PASS_FLOATS: usize = 48;
/// Bytes in one pass record.
const PASS_BYTES: u32 = 192;
/// Floats in one instance record.
const INSTANCE_FLOATS: usize = 24;
/// Floats in one globals record.
const GLOBALS_FLOATS: usize = 49 * 4;
/// Floats in one light record.
const LIGHT_FLOATS: usize = 16;
/// Floats in one shadow view record.
const SHADOW_VIEW_FLOATS: usize = 24;
/// Floats in one billboard record.
const BILLBOARD_FLOATS: usize = 20;
/// The most views one frame renders; later ones (in render order) are ignored.
const MAX_VIEWS: usize = 1024;
/// Marks "no pipeline" in a resolved draw.
const NO_PIPELINE: u16 = u16::MAX;

/// Which target a view (and its passes) belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TargetRef {
    /// The target handed to the render call.
    Output,
    /// A render target, by pool slot.
    Texture(u32),
}

/// A caller's draw of one submesh with everything looked up. Its
/// instance record sits in the instance stream at its position here plus
/// one.
#[derive(Clone, Copy)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about one draw, read together in hot loops"
)]
struct Resolved {
    mesh: u32,
    material: u32,
    first_index: u32,
    index_count: u32,
    layers: u32,
    bounds: Aabb3,
    centre: Vec3,
    radius: f32,
    casts: bool,
    transparent: bool,
    masked: bool,
    /// Whether the transform mirrors, which reverses triangle winding.
    mirrored: bool,
    sort_bias: i16,
    /// Pipelines by whether the winding reaches the screen reversed.
    lit: [u16; 2],
    outline: [u16; 2],
    prepass: [u16; 2],
    shadow: u16,
}

/// A resolved draw chosen for one pass, with its sort key.
#[derive(Clone, Copy)]
struct PassItem {
    key: u64,
    resolved: u32,
    depth: f32,
}

/// Which pipeline of a resolved draw a pass uses.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Emit {
    Lit,
    Prepass,
    Shadow,
}

/// One mesh draw call, recorded before the device draw is built.
#[derive(Clone, Copy)]
struct PlannedMesh {
    list: u16,
    rect: u16,
    pipeline: u16,
    /// How many bind groups the pipeline takes (scene, textures, lighting).
    groups: u8,
    /// Depth and bias when the draw goes through the transparent queue.
    sorted: Option<(f32, i16)>,
    mesh: u32,
    material: u32,
    first_index: u32,
    index_count: u32,
    /// The run's first entry in the draw-index stream.
    first_instance: u32,
    instances: u32,
    pass: u32,
}

/// How a view's background is put down.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SkyDraw {
    /// After the opaque surfaces, where nothing nearer was drawn.
    Behind,
    /// First, over the whole viewport, resetting depth.
    Clear,
    /// First, resetting depth only.
    DepthOnly,
    /// First in a prepass, resetting depth and normals.
    Prepass,
}

/// Which pipeline family an overlay or scene draw of lines or billboards uses.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Surface {
    /// The HDR scene target, depth tested.
    Scene,
    /// The output target, after tone mapping.
    Output,
    /// A render target's image, after tone mapping.
    Texture,
}

/// One step of building the draw lists, in order.
#[derive(Clone, Copy)]
enum Planned {
    Mesh(PlannedMesh),
    Sky {
        list: u16,
        view: u16,
        how: SkyDraw,
    },
    Extension {
        list: u16,
        view: u16,
        phase: Phase,
    },
    FlushTransparent {
        list: u16,
    },
    Lines {
        list: u16,
        view: u16,
        first: u32,
        count: u32,
        surface: Surface,
    },
    Billboards {
        list: u16,
        run: BillboardRun,
        surface: Surface,
        depth: f32,
    },
    Resolve {
        list: u16,
        view: u16,
        target: TargetRef,
    },
}

/// One render pass of the frame.
#[derive(Clone, Copy)]
enum PassPlan {
    LocalShadows {
        list: u16,
    },
    SunShadows {
        list: u16,
    },
    Prepass {
        list: u16,
        target: TargetRef,
        clear_depth: bool,
        clear_normals: bool,
    },
    Scene {
        list: u16,
        target: TargetRef,
        clear: bool,
        load_depth: bool,
    },
    /// The blended half of a view's scene: colour loaded, depth attached
    /// read-only so its draws may also sample it.
    Transparent {
        list: u16,
        target: TargetRef,
    },
    Resolve {
        list: u16,
        target: TargetRef,
    },
    /// The post chain in place of the output target's resolve.
    Post,
    /// Both shadow maps cleared, the first time they are bound.
    ClearShadowMaps,
    /// The output cleared to black, when no view draws to it.
    ClearOutput,
    /// A render target's image cleared, the first time it could be sampled.
    ClearTarget {
        slot: u32,
    },
    Overlay {
        list: u16,
        target: TargetRef,
    },
}

/// A view after its matrices have been taken apart.
#[derive(Clone, Copy)]
struct ViewInfo {
    index: u32,
    target: TargetRef,
    basis: ViewBasis,
    rect: u16,
    pass: u32,
    context: ViewContext,
    encode: bool,
    exposure: f32,
}

/// A spot or point light chosen to cast shadows in one view.
#[derive(Clone, Copy)]
struct ShadowPick {
    score: f32,
    light: u32,
}

/// Buffers reused from frame to frame so a steady scene allocates nothing.
#[derive(Default)]
pub(crate) struct Scratch {
    order: Vec<u32>,
    views: Vec<ViewInfo>,
    rects: Vec<(Viewport, ScissorRect)>,
    resolved: Vec<Resolved>,
    items: Vec<PassItem>,
    outlines: Vec<PlannedMesh>,
    plan: Vec<Planned>,
    passes: Vec<PassPlan>,
    queue: Vec<QueuedDraw>,
    /// The frame's lights after sanitising; invalid ones are left out.
    lights: Vec<Light>,
    cluster_lights: Vec<ClusterLight>,
    view_lights: Vec<ClusterLight>,
    light_layers: Vec<u32>,
    light_shadow: Vec<i32>,
    picks: Vec<ShadowPick>,
    /// Which of the frame's billboards can be drawn at all.
    billboard_ok: Vec<bool>,
    /// A view's depth-tested billboards, farthest first.
    billboard_order: Vec<(f32, u32)>,
    /// The frame's sun and environment after sanitising.
    sun: Option<DirectionalLight>,
    environment: Environment,
    time: f32,
    /// Whether any view shows winding as authored, and any reversed.
    view_windings: [bool; 2],
    /// The view whose camera drives the post chain this frame.
    post_view: Option<u16>,
    frame_passes: Vec<FramePass<'static>>,
    frame_writes: Vec<BufferWrite<'static>>,
}

/// An empty vector that keeps `source`'s allocation when the two element
/// types have the same layout (they differ only in a lifetime here).
fn recycle<A, B>(mut source: Vec<A>) -> Vec<B> {
    source.clear();
    source.into_iter().filter_map(|_| None::<B>).collect()
}

/// The polynomial the shaders evaluate for ambient light, in the order
/// `1, y, z, x, xy, yz, 3z²-1, xz, x²-y²`.
pub(crate) fn ambient_coefficients(ambient: &Ambient) -> [[f32; 3]; 9] {
    let mut out = [[0.0_f32; 3]; 9];
    match *ambient {
        Ambient::Constant(color) => out[0] = color,
        Ambient::Hemisphere { sky, ground } => {
            for channel in 0..3 {
                out[0][channel] = f32::midpoint(sky[channel], ground[channel]);
                out[1][channel] = (sky[channel] - ground[channel]) * 0.5;
            }
        }
        Ambient::Trilight {
            sky,
            equator,
            ground,
        } => {
            // A quadratic in the normal's height through the three
            // colours, with y² rewritten in the polynomial's own terms.
            for channel in 0..3 {
                let linear = (sky[channel] - ground[channel]) * 0.5;
                let quadratic = f32::midpoint(sky[channel], ground[channel]) - equator[channel];
                out[0][channel] = equator[channel] + quadratic / 3.0;
                out[1][channel] = linear;
                out[6][channel] = -quadratic / 6.0;
                out[8][channel] = -quadratic * 0.5;
            }
        }
        Ambient::SphericalHarmonics(radiance) => {
            // Basis constants times the cosine lobe's band weights
            // (1, 2/3, 1/4), which turn radiance into irradiance over pi.
            const WEIGHTS: [f32; 9] = [
                0.282_095,
                0.488_603 * 2.0 / 3.0,
                0.488_603 * 2.0 / 3.0,
                0.488_603 * 2.0 / 3.0,
                1.092_548 * 0.25,
                1.092_548 * 0.25,
                0.315_392 * 0.25,
                1.092_548 * 0.25,
                0.546_274 * 0.25,
            ];
            for (index, weight) in WEIGHTS.iter().enumerate() {
                for channel in 0..3 {
                    out[index][channel] = radiance[index][channel] * weight;
                }
            }
        }
    }
    out
}

/// Writes one four-float row of a record.
fn set_row(record: &mut [f32], index: usize, values: [f32; 4]) {
    record[index * 4..index * 4 + 4].copy_from_slice(&values);
}

/// Whether the shaders must apply the sRGB transfer themselves for `format`.
fn needs_encode(format: Format) -> bool {
    matches!(
        format,
        Format::Rgba8Unorm | Format::Bgra8Unorm | Format::Rgb10a2Unorm
    )
}

/// The matrix taking a light's clip space to atlas coordinates times `w`.
fn atlas_matrix(view_projection: &Mat4, tile: [f32; 4]) -> Mat4 {
    let to_atlas = Mat4::from_cols(
        Vec4::new(tile[0], 0.0, 0.0, 0.0),
        Vec4::new(0.0, tile[1], 0.0, 0.0),
        Vec4::new(0.0, 0.0, 1.0, 0.0),
        Vec4::new(tile[2], tile[3], 0.0, 1.0),
    );
    to_atlas * *view_projection
}

/// Front-to-back depth in 24 bits. A depth that is not a number sorts first.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to 0..=1 before scaling; a NaN casts to zero"
)]
fn depth_bits(depth: f32, far: f32) -> u64 {
    ((depth / far.max(1.0e-3)).clamp(0.0, 1.0) * 16_777_215.0) as u64
}

fn rect_of(pixels: [u32; 4]) -> (Viewport, ScissorRect) {
    #[expect(
        clippy::cast_precision_loss,
        reason = "target sizes are far below 2^24"
    )]
    let viewport = Viewport::new(
        pixels[0] as f32,
        pixels[1] as f32,
        pixels[2] as f32,
        pixels[3] as f32,
    );
    (
        viewport,
        ScissorRect::new(pixels[0], pixels[1], pixels[2], pixels[3]),
    )
}

/// Whether a window frame ran on the device: it was presented, or it was
/// submitted and the swapchain reported stale only at present. A window
/// target advances its frame slot after each submission, so a slot that
/// moved tells the two `NeedsResize` cases apart. With one frame in
/// flight the slot never moves, and a stale outcome counts as not run
/// (its first-use clears are repeated, which is safe).
#[cfg(feature = "present")]
fn window_frame_ran(
    outcome: renew_rhi::PresentOutcome,
    slot_before: usize,
    slot_after: usize,
    frames_in_flight: usize,
) -> bool {
    matches!(outcome, renew_rhi::PresentOutcome::Presented)
        || (frames_in_flight > 1 && slot_after != slot_before)
}

/// Whether a billboard can be drawn: a finite place, a finite positive
/// size no larger than the world, finite colour, coordinates and turn.
fn billboard_is_sound(billboard: &Billboard) -> bool {
    sanitize::finite_vec(billboard.position)
        && billboard
            .size
            .iter()
            .all(|side| side.is_finite() && *side > 0.0 && *side <= MAX_DISTANCE)
        && billboard.color.iter().all(|channel| channel.is_finite())
        && billboard.uv_rect.iter().all(|value| value.is_finite())
        && billboard.rotation.is_finite()
        && billboard.axis.is_none_or(sanitize::finite_vec)
}

/// Whether two billboards can share one instanced draw.
fn billboards_batch(a: &Billboard, b: &Billboard) -> bool {
    a.texture == b.texture && a.sampler == b.sampler && a.blend == b.blend
}

/// The bind group showing `texture` through `sampler` on a billboard.
pub(crate) fn billboard_group_in<'a>(
    textures: &'a Pool<GpuTexture>,
    groups: &'a [(TextureHandle, SamplerHandle, BindGroup)],
    texture: TextureHandle,
    sampler: Option<SamplerHandle>,
) -> Option<&'a BindGroup> {
    match sampler {
        None => textures
            .get(texture.index(), texture.generation())
            .and_then(|texture| texture.group.as_ref()),
        Some(sampler) => groups
            .iter()
            .find(|(have_texture, have_sampler, _)| {
                *have_texture == texture && *have_sampler == sampler
            })
            .map(|(_, _, group)| group),
    }
}

impl Renderer {
    /// Renders `frame` into an offscreen target.
    ///
    /// No frame description stops the frame: see [`Frame`] for what is
    /// left out or replaced when its numbers are not usable, and
    /// [`FrameStats`] for the counters that report it.
    ///
    /// # Errors
    ///
    /// [`RenderError::OutputFormat`] when the target's format is not the
    /// renderer's, or any device refusal.
    pub fn render_offscreen(
        &mut self,
        target: &mut OffscreenTarget,
        frame: &Frame,
        extensions: &mut [&mut dyn RenderExtension],
    ) -> Result<FrameStats, RenderError> {
        if target.surface_format() != self.desc.output_format {
            return Err(RenderError::OutputFormat);
        }
        let extent = target.extent();
        // An offscreen frame waits for the device, so the one before it
        // has finished: a write into the material table waits for nothing.
        self.render_with(extent, frame, extensions, true, |composed| {
            target.render_frame(composed).map(|()| ((), true))
        })?;
        Ok(self.stats)
    }

    /// Renders `frame` into a window and presents it.
    ///
    /// A window that is minimised, or whose swapchain turned stale,
    /// answers [`PresentOutcome::NeedsResize`](renew_rhi::PresentOutcome).
    /// When the swapchain was found stale before the frame was submitted,
    /// nothing was drawn: the renderer keeps no record of that frame
    /// (first-use clears stay owed, post-processing history is forgotten,
    /// and extensions hear [`RenderExtension::frame_dropped`]). When it was
    /// found stale only at present, the frame ran and counts as drawn.
    ///
    /// # Errors
    ///
    /// As [`render_offscreen`](Self::render_offscreen).
    #[cfg(feature = "present")]
    pub fn render_window(
        &mut self,
        target: &mut renew_rhi::WindowTarget,
        frame: &Frame,
        extensions: &mut [&mut dyn RenderExtension],
    ) -> Result<(renew_rhi::PresentOutcome, FrameStats), RenderError> {
        if target.surface_format() != self.desc.output_format {
            return Err(RenderError::OutputFormat);
        }
        let extent = target.extent();
        if extent.width == 0 || extent.height == 0 {
            return Ok((renew_rhi::PresentOutcome::NeedsResize, self.stats));
        }
        let outcome = self.render_with(extent, frame, extensions, false, |composed| {
            // A frame dropped before submission rendered nothing, so
            // nothing it would have cleared is clear; one submitted and
            // then presented stale did run.
            let slot = target.frame_slot();
            target.render_frame(composed).map(|outcome| {
                let ran = window_frame_ran(
                    outcome,
                    slot,
                    target.frame_slot(),
                    target.frames_in_flight(),
                );
                (outcome, ran)
            })
        })?;
        Ok((outcome, self.stats))
    }

    /// The four steps, with the submission left to the caller's target.
    /// `device_idle` says the device has finished every earlier frame.
    /// `submit` answers its value and whether the frame was really
    /// recorded and executed.
    fn render_with<T>(
        &mut self,
        extent: Extent,
        frame: &Frame,
        extensions: &mut [&mut dyn RenderExtension],
        device_idle: bool,
        submit: impl FnOnce(&renew_rhi::Frame<'_>) -> Result<(T, bool), TargetError>,
    ) -> Result<T, RenderError> {
        self.ensure_output_scene(extent)?;
        // Before the plan: instance records name where their material's
        // record is read this frame.
        let materials_replaced = self.flush_materials(device_idle)?;
        let mut stats = FrameStats {
            values_sanitized: core::mem::take(&mut self.pending_repairs),
            bytes_uploaded: core::mem::take(&mut self.material_table_bytes),
            ..FrameStats::default()
        };
        let mut composed = self.plan(extent, frame, &mut stats);
        if composed.is_ok() {
            composed = self.bind(frame, materials_replaced);
        }
        if composed.is_ok() {
            composed = self.build(frame, extensions, &mut stats);
        }
        let abandoned = composed.is_err();
        let result = match composed {
            Ok(()) => self.submit(extensions, &mut stats, submit),
            Err(error) => Err(error),
        };
        if !matches!(result, Ok((_, true))) {
            // Composed (perhaps in part) but never run: dropped at
            // acquire, refused, or abandoned on an error. Whatever the
            // frame prepared to read back next frame was never written.
            self.forget_frame_history();
            for extension in extensions.iter_mut() {
                extension.frame_dropped();
            }
        }
        let result = result.map(|(value, _)| value);
        if abandoned {
            return result;
        }
        // One line when a count of something left out changes, not one per frame.
        let previous = self.stats;
        if stats.draws_invalid > 0 && stats.draws_invalid != previous.draws_invalid {
            renew_diag::warn!(
                "{} draws were skipped: a mesh, submesh or material that does not exist, or a transform or bounds that are not finite",
                stats.draws_invalid
            );
        }
        if stats.draws_unposed > 0 && stats.draws_unposed != previous.draws_unposed {
            renew_diag::warn!(
                "{} skinned draws had a joint palette too short for their mesh and were drawn in the bind pose",
                stats.draws_unposed
            );
        }
        if stats.views_invalid > 0 && stats.views_invalid != previous.views_invalid {
            renew_diag::warn!(
                "{} views were skipped: matrices or a viewport that are not finite or cannot be inverted",
                stats.views_invalid
            );
        }
        if stats.lights_invalid > 0 && stats.lights_invalid != previous.lights_invalid {
            renew_diag::warn!(
                "{} lights were skipped: a position, direction or range that is not a finite number",
                stats.lights_invalid
            );
        }
        self.stats = stats;
        result
    }

    /// Looks up every draw's mesh, material and pipelines, and writes its
    /// instance record.
    #[expect(
        clippy::too_many_lines,
        reason = "one step of the frame, kept in the order it runs"
    )]
    fn resolve_draws(
        &mut self,
        frame: &Frame,
        repairs: &mut Repairs,
        stats: &mut FrameStats,
    ) -> Result<(), RenderError> {
        self.scratch.resolved.clear();
        let joint_total = u32::try_from(frame.joints.len()).unwrap_or(u32::MAX);
        let windings = self.scratch.view_windings;
        for draw in &frame.draws {
            let SceneDraw { mesh, material, .. } = *draw;
            let Some(gpu_mesh) = self.meshes.get(mesh.index(), mesh.generation()) else {
                stats.draws_invalid += 1;
                continue;
            };
            let Some(gpu_material) = self.materials.get(material.index(), material.generation())
            else {
                stats.draws_invalid += 1;
                continue;
            };
            if !sanitize::finite_mat(&draw.transform) {
                stats.draws_invalid += 1;
                continue;
            }
            let desc = gpu_material.desc;
            let skinned = gpu_mesh.skinned;
            let local_bounds = gpu_mesh.bounds;
            let joint_count = gpu_mesh.joint_count;
            let joint_base = match draw.joints {
                Some(range)
                    if skinned
                        && range.count >= joint_count
                        && range.first.saturating_add(range.count) <= joint_total =>
                {
                    // Slot zero of the joint stream holds an identity.
                    range.first + 1
                }
                Some(_) if skinned => {
                    // A palette that cannot pose the mesh: drawn in the
                    // bind pose, and counted so the cause can be found.
                    stats.draws_unposed += 1;
                    NO_JOINTS
                }
                _ => NO_JOINTS,
            };
            let (first_sub, sub_count) = if draw.submesh == SceneDraw::ALL_SUBMESHES {
                (0, gpu_mesh.submeshes.len())
            } else if (draw.submesh as usize) < gpu_mesh.submeshes.len() {
                (draw.submesh as usize, 1)
            } else {
                stats.draws_invalid += 1;
                continue;
            };
            let bounds = match (draw.bounds, draw.joints) {
                (Some(bounds), _) => sanitize::finite_aabb(&bounds).then_some(bounds),
                (None, Some(range)) if joint_base != NO_JOINTS => {
                    // Every posed vertex is a blend of its bind position
                    // moved by the joints it follows, so the bind box
                    // carried by each used joint encloses the posed mesh.
                    let first = range.first as usize;
                    let used = joint_count.min(range.count) as usize;
                    let mut posed = transform_aabb(&draw.transform, &local_bounds);
                    let mut any = false;
                    for joint in frame.joints.get(first..first + used).unwrap_or(&[]) {
                        let moved = transform_aabb(&(draw.transform * *joint), &local_bounds);
                        posed = match (posed, moved, any) {
                            (Some(sum), Some(moved), true) => Some(sum.union(moved)),
                            (Some(_), Some(moved), false) => Some(moved),
                            _ => None,
                        };
                        any = true;
                    }
                    posed
                }
                _ => transform_aabb(&draw.transform, &local_bounds),
            };
            let Some(bounds) = bounds else {
                stats.draws_invalid += 1;
                continue;
            };
            let transparent = desc.alpha.is_transparent();
            let masked = desc.alpha.has_holes();
            let casts = draw.cast_shadows && desc.cast_shadows && !transparent;
            let mirrored = sanitize::linear_determinant(&draw.transform) < 0.0;
            // Quantised and bounded, so a bias animated every frame cannot
            // grow the pipeline table without bound; not a number is none.
            let bias = if desc.depth_bias.is_finite() {
                (desc.depth_bias.clamp(-16.0, 16.0) * 4.0).round() / 4.0 + 0.0
            } else {
                0.0
            };
            let mut lit = [NO_PIPELINE; 2];
            let mut outline = [NO_PIPELINE; 2];
            let mut prepass = [NO_PIPELINE; 2];
            for reversed in [false, true] {
                // The winding reaches the screen reversed when exactly one
                // of the transform and the view mirrors; build only the
                // variants some view of this frame will use.
                if !windings[usize::from(reversed != mirrored)] {
                    continue;
                }
                // Both faces are drawn either way, so one pipeline serves.
                let flipped = reversed && !desc.double_sided;
                let key = |kind: PipelineKind| PipelineKey {
                    kind,
                    skinned,
                    double_sided: desc.double_sided,
                    blended: false,
                    flipped,
                    bias: 0,
                };
                let slot = usize::from(reversed);
                lit[slot] = u16::try_from(self.pipeline_index(PipelineKey {
                    blended: transparent,
                    bias: bias.to_bits(),
                    ..key(PipelineKind::Lit)
                })?)
                .unwrap_or(NO_PIPELINE);
                if desc.outline.is_some() && !transparent {
                    outline[slot] = u16::try_from(self.pipeline_index(PipelineKey {
                        double_sided: false,
                        flipped: reversed,
                        ..key(PipelineKind::Outline)
                    })?)
                    .unwrap_or(NO_PIPELINE);
                }
                if !transparent {
                    prepass[slot] = u16::try_from(self.pipeline_index(key(PipelineKind::Prepass))?)
                        .unwrap_or(NO_PIPELINE);
                }
            }
            let shadow = if casts {
                u16::try_from(self.pipeline_index(PipelineKey {
                    kind: if masked {
                        PipelineKind::ShadowMasked
                    } else {
                        PipelineKind::Shadow
                    },
                    skinned,
                    double_sided: true,
                    blended: false,
                    flipped: false,
                    bias: 0,
                })?)
                .unwrap_or(NO_PIPELINE)
            } else {
                NO_PIPELINE
            };
            let color = repairs.color_alpha(draw.color);
            let material_reference = self.material_reference(material.index());
            let centre = bounds.center();
            let radius = (bounds.max() - centre).length();
            let Some(gpu_mesh) = self.meshes.get(mesh.index(), mesh.generation()) else {
                continue;
            };
            for submesh in &gpu_mesh.submeshes[first_sub..first_sub + sub_count] {
                stats.draws_submitted += 1;
                let mut record = [0.0_f32; INSTANCE_FLOATS];
                record[..16].copy_from_slice(&to_array(&draw.transform));
                record[16..20].copy_from_slice(&color);
                record[20] = f32::from_bits(material_reference);
                record[21] = f32::from_bits(joint_base);
                self.streams.instances.push_f32(&record);
                self.scratch.resolved.push(Resolved {
                    mesh: mesh.index(),
                    material: material.index(),
                    first_index: submesh.first_index,
                    index_count: submesh.index_count,
                    layers: draw.layers,
                    bounds,
                    centre,
                    radius,
                    casts,
                    transparent,
                    masked,
                    mirrored,
                    sort_bias: draw.sort_bias,
                    lit,
                    outline,
                    prepass,
                    shadow,
                });
            }
        }
        Ok(())
    }

    /// Lists the instances of `scratch.items[range]` (already sorted) in
    /// the draw-index stream and records one planned draw per run of
    /// identical state. `view_reversed` says whether the view itself
    /// shows winding reversed.
    #[expect(clippy::too_many_arguments, reason = "one pass's worth of placement")]
    fn emit(
        &mut self,
        range: core::ops::Range<usize>,
        list: u16,
        rect: u16,
        pass: u32,
        emit: Emit,
        view_reversed: bool,
        stats: &mut FrameStats,
    ) {
        let scratch = &mut self.scratch;
        scratch.outlines.clear();
        let mut open: Option<PlannedMesh> = None;
        for item in &scratch.items[range] {
            let resolved = &scratch.resolved[item.resolved as usize];
            let winding = usize::from(resolved.mirrored != view_reversed);
            let (pipeline, groups) = match emit {
                Emit::Lit => (resolved.lit[winding], 3),
                Emit::Prepass => (resolved.prepass[winding], 2),
                Emit::Shadow => (resolved.shadow, if resolved.masked { 2 } else { 1 }),
            };
            if pipeline == NO_PIPELINE {
                continue;
            }
            // Record zero of the instance stream is a placeholder.
            let slot = self.streams.draw_indices.push_u32(&[item.resolved + 1]) / 4;
            let sorted = (emit == Emit::Lit && resolved.transparent)
                .then_some((item.depth, resolved.sort_bias));
            // Shadow casters without holes read no material, so runs of
            // different materials still merge.
            let material_matters = groups > 1;
            let continues = open.as_ref().is_some_and(|batch| {
                sorted.is_none()
                    && batch.pipeline == pipeline
                    && batch.mesh == resolved.mesh
                    && batch.first_index == resolved.first_index
                    && batch.index_count == resolved.index_count
                    && (!material_matters || batch.material == resolved.material)
                    && batch.first_instance + batch.instances == slot
            });
            if continues {
                if let Some(batch) = open.as_mut() {
                    batch.instances += 1;
                }
            } else {
                if let Some(batch) = open.take() {
                    scratch.plan.push(Planned::Mesh(batch));
                }
                open = Some(PlannedMesh {
                    list,
                    rect,
                    pipeline,
                    groups,
                    sorted,
                    mesh: resolved.mesh,
                    material: resolved.material,
                    first_index: resolved.first_index,
                    index_count: resolved.index_count,
                    first_instance: slot,
                    instances: 1,
                    pass,
                });
                if emit == Emit::Shadow {
                    stats.shadow_draw_calls += 1;
                } else {
                    stats.draw_calls += 1;
                }
            }
            if emit == Emit::Lit {
                stats.instances += 1;
                stats.triangles += u64::from(resolved.index_count / 3);
                let hull_pipeline = resolved.outline[winding];
                if hull_pipeline != NO_PIPELINE {
                    // The hull reuses the surface's entry in the stream.
                    let merged = scratch.outlines.last_mut().filter(|hull| {
                        hull.pipeline == hull_pipeline
                            && hull.mesh == resolved.mesh
                            && hull.material == resolved.material
                            && hull.first_index == resolved.first_index
                            && hull.index_count == resolved.index_count
                            && hull.first_instance + hull.instances == slot
                    });
                    if let Some(hull) = merged {
                        hull.instances += 1;
                    } else {
                        scratch.outlines.push(PlannedMesh {
                            list,
                            rect,
                            pipeline: hull_pipeline,
                            groups: 3,
                            sorted: None,
                            mesh: resolved.mesh,
                            material: resolved.material,
                            first_index: resolved.first_index,
                            index_count: resolved.index_count,
                            first_instance: slot,
                            instances: 1,
                            pass,
                        });
                        stats.draw_calls += 1;
                    }
                }
            }
        }
        if let Some(batch) = open.take() {
            scratch.plan.push(Planned::Mesh(batch));
        }
        for hull in scratch.outlines.drain(..) {
            scratch.plan.push(Planned::Mesh(hull));
        }
    }

    /// Chooses the shadow casters inside `planes`, sorts them and emits
    /// them into `list`.
    fn emit_casters(
        &mut self,
        planes: &CullPlanes,
        layers: u32,
        list: u16,
        rect: u16,
        pass: u32,
        stats: &mut FrameStats,
    ) {
        self.scratch.items.clear();
        for (index, resolved) in self.scratch.resolved.iter().enumerate() {
            if !resolved.casts || resolved.shadow == NO_PIPELINE || resolved.layers & layers == 0 {
                continue;
            }
            if !planes.intersects_aabb(&resolved.bounds) {
                continue;
            }
            let material = if resolved.masked {
                u64::from(resolved.material & 0xFFFF)
            } else {
                0
            };
            let key = (u64::from(resolved.shadow) << 48)
                | (material << 32)
                | (u64::from(resolved.mesh & 0xFFFF) << 16)
                | u64::from(resolved.first_index & 0xFFFF);
            self.scratch.items.push(PassItem {
                key,
                resolved: u32::try_from(index).unwrap_or(u32::MAX),
                depth: 0.0,
            });
        }
        self.scratch.items.sort_unstable_by_key(|item| item.key);
        let all = self.scratch.items.len();
        self.emit(0..all, list, rect, pass, Emit::Shadow, false, stats);
    }

    /// Appends a pass record and returns its index. `params` holds the
    /// frame time, the index of the view's globals record, the diagnostic
    /// view's number, and one when the view shows winding reversed.
    fn push_pass(
        &mut self,
        view_projection: &Mat4,
        basis: Option<&ViewBasis>,
        viewport: [u32; 4],
        pixels_per_metre: f32,
        params: [f32; 4],
    ) -> u32 {
        let mut record = [0.0_f32; PASS_FLOATS];
        record[..16].copy_from_slice(&to_array(view_projection));
        #[expect(clippy::cast_precision_loss, reason = "pixel sizes")]
        {
            if let Some(basis) = basis {
                // Camera-relative: the shaders take only directions from
                // it, which then stay precise far from the origin.
                record[16..32].copy_from_slice(&to_array(&basis.relative_inverse_view_projection));
                record[32..36].copy_from_slice(&[
                    basis.position.x,
                    basis.position.y,
                    basis.position.z,
                    pixels_per_metre,
                ]);
                record[36..40].copy_from_slice(&[
                    basis.forward.x,
                    basis.forward.y,
                    basis.forward.z,
                    if basis.perspective { 1.0 } else { 0.0 },
                ]);
            }
            record[40..44].copy_from_slice(&[
                viewport[0] as f32,
                viewport[1] as f32,
                viewport[2] as f32,
                viewport[3] as f32,
            ]);
            record[44..48].copy_from_slice(&params);
        }
        self.streams.passes.push_f32(&record) / PASS_BYTES
    }

    /// Next unused draw list, emptied.
    fn take_list(&mut self, used: &mut usize) -> u16 {
        if *used == self.draw_lists.len() {
            self.draw_lists.push(DrawList::new());
        }
        self.draw_lists[*used].clear();
        *used += 1;
        u16::try_from(*used - 1).unwrap_or(u16::MAX)
    }

    fn push_rect(&mut self, pixels: [u32; 4]) -> u16 {
        self.scratch.rects.push(rect_of(pixels));
        u16::try_from(self.scratch.rects.len() - 1).unwrap_or(u16::MAX)
    }

    /// Appends one billboard's instance record and returns its index in
    /// the billboard stream.
    fn push_billboard(&mut self, billboard: &Billboard) -> u32 {
        let axis = billboard.axis.and_then(Vec3::try_normalize);
        let locked = axis.is_some();
        let axis = axis.unwrap_or(Vec3::Y);
        let record: [f32; BILLBOARD_FLOATS] = [
            billboard.position.x,
            billboard.position.y,
            billboard.position.z,
            billboard.rotation,
            billboard.size[0],
            billboard.size[1],
            if locked { 1.0 } else { 0.0 },
            0.0,
            billboard.color[0].clamp(0.0, MAX_RADIANCE),
            billboard.color[1].clamp(0.0, MAX_RADIANCE),
            billboard.color[2].clamp(0.0, MAX_RADIANCE),
            billboard.color[3].clamp(0.0, 1.0),
            billboard.uv_rect[0],
            billboard.uv_rect[1],
            billboard.uv_rect[2],
            billboard.uv_rect[3],
            axis.x,
            axis.y,
            axis.z,
            0.0,
        ];
        self.streams.billboards.push_f32(&record) / BILLBOARD_RECORD_BYTES
    }

    /// Step one: make the frame safe, fill the streams and record every
    /// pass and draw.
    #[expect(clippy::too_many_lines, reason = "one frame, in the order it is drawn")]
    fn plan(
        &mut self,
        extent: Extent,
        frame: &Frame,
        stats: &mut FrameStats,
    ) -> Result<(), RenderError> {
        let streams = &mut self.streams;
        for stream in [
            &mut streams.passes,
            &mut streams.instances,
            &mut streams.draw_indices,
            &mut streams.joints,
            &mut streams.globals,
            &mut streams.lights,
            &mut streams.cells,
            &mut streams.indices,
            &mut streams.shadow_views,
            &mut streams.lines,
            &mut streams.billboards,
        ] {
            stream.clear();
        }
        let scratch = &mut self.scratch;
        scratch.order.clear();
        scratch.views.clear();
        scratch.rects.clear();
        scratch.plan.clear();
        scratch.passes.clear();
        scratch.queue.clear();
        scratch.lights.clear();
        scratch.cluster_lights.clear();
        scratch.light_layers.clear();
        scratch.billboard_ok.clear();
        scratch.post_view = None;
        let mut lists_used = 0_usize;
        let mut repairs = Repairs::default();

        // The frame boundary: everything below works from these copies.
        scratch.time = repairs.range(frame.time, -1.0e9, 1.0e9, 0.0);
        scratch.sun = frame.sun.and_then(|sun| sanitize::sun(&sun, &mut repairs));
        scratch.environment = sanitize::environment(&frame.environment, &mut repairs);
        for light in &frame.lights {
            if sanitize::lights_nothing(light) {
                continue;
            }
            match sanitize::light(light, &mut repairs) {
                Some(light) => {
                    let (cluster, layers) = match light {
                        Light::Point(point) => (
                            ClusterLight {
                                position: point.position,
                                range: point.range,
                                direction: Vec3::Y,
                                cos_outer: -2.0,
                            },
                            point.layers,
                        ),
                        Light::Spot(spot) => (
                            ClusterLight {
                                position: spot.position,
                                range: spot.range,
                                direction: spot.direction,
                                cos_outer: spot.outer_angle.cos(),
                            },
                            spot.layers,
                        ),
                    };
                    scratch.lights.push(light);
                    scratch.cluster_lights.push(cluster);
                    scratch.light_layers.push(layers);
                }
                None => stats.lights_invalid += 1,
            }
        }
        stats.lights_submitted = u32::try_from(frame.lights.len()).unwrap_or(u32::MAX);
        for billboard in &frame.billboards {
            let sound = billboard_is_sound(billboard);
            if !sound {
                stats.overlays_invalid += 1;
            }
            scratch.billboard_ok.push(sound);
        }
        stats.billboards = u32::try_from(frame.billboards.len()).unwrap_or(u32::MAX);

        // An image may only be sampled once something has been drawn
        // into it, so shadow maps and render targets nothing has
        // rendered yet are cleared once.
        if !self.shadow_maps_ready {
            scratch.passes.push(PassPlan::ClearShadowMaps);
        }
        for slot in 0..self.targets.slot_count() {
            let slot = u32::try_from(slot).unwrap_or(u32::MAX);
            if let Some(target) = self.targets.slot(slot as usize)
                && !self.ready_targets.contains(&(slot, target.generation))
            {
                scratch.passes.push(PassPlan::ClearTarget { slot });
            }
        }

        // Joints: the whole table, every frame. Slot zero of every stream
        // a shader indexes is always present.
        streams.joints.push_f32(&to_array(&Mat4::IDENTITY));
        for joint in &frame.joints {
            streams.joints.push_f32(&to_array(joint));
        }
        streams.instances.push_f32(&[0.0; INSTANCE_FLOATS]);
        streams.draw_indices.push_u32(&[0]);
        streams.shadow_views.push_f32(&[0.0; SHADOW_VIEW_FLOATS]);
        streams.indices.push_u32(&[0]);
        streams.lights.push_f32(&[0.0; LIGHT_FLOATS]);

        // View order: render targets first (so later views can sample
        // them), then the output; within each, by `order` then position.
        for index in 0..frame.views.len() {
            scratch.order.push(u32::try_from(index).unwrap_or(u32::MAX));
        }
        {
            let targets = &self.targets;
            scratch
                .order
                .retain(|&index| match frame.views[index as usize].target {
                    ViewTarget::Output => true,
                    ViewTarget::Texture(handle) => {
                        targets.get(handle.index(), handle.generation()).is_some()
                    }
                });
            scratch.order.sort_unstable_by_key(|&index| {
                let view = &frame.views[index as usize];
                let group = match view.target {
                    ViewTarget::Texture(handle) => u64::from(handle.index()),
                    ViewTarget::Output => u64::from(u32::MAX) + 1,
                };
                (group, view.order, index)
            });
            scratch.order.truncate(MAX_VIEWS);
        }
        // Which windings the frame's views show, so only the pipelines
        // that will be used are built: a view whose view-projection has a
        // negative determinant (a reflection) reverses every triangle.
        scratch.view_windings = [false; 2];
        for &index in &scratch.order {
            let view = &frame.views[index as usize];
            let determinant = (view.projection * view.view).determinant();
            if determinant.is_finite() {
                scratch.view_windings[usize::from(determinant < 0.0)] = true;
            }
        }

        self.resolve_draws(frame, &mut repairs, stats)?;

        // Debug lines: depth-tested first, then overlay; a segment with an
        // end, width or colour that is not finite is left out.
        let mut line_counts = [0_u32; 2];
        for (slot, depth) in [DebugDepth::Tested, DebugDepth::Overlay]
            .into_iter()
            .enumerate()
        {
            for line in frame.debug.lines(depth) {
                if line.iter().all(|value| value.is_finite()) {
                    self.streams.lines.push_f32(line);
                    line_counts[slot] += 1;
                } else {
                    stats.overlays_invalid += 1;
                }
            }
        }
        let [tested_line_count, overlay_line_count] = line_counts;
        stats.debug_lines = tested_line_count.saturating_add(overlay_line_count);

        // Views, grouped by target.
        let mut cursor = 0;
        while cursor < self.scratch.order.len() {
            let first_view = &frame.views[self.scratch.order[cursor] as usize];
            let target = match first_view.target {
                ViewTarget::Output => TargetRef::Output,
                ViewTarget::Texture(handle) => TargetRef::Texture(handle.index()),
            };
            let target_extent = match target {
                TargetRef::Output => extent,
                TargetRef::Texture(slot) => self
                    .targets
                    .slot(slot as usize)
                    .map_or(extent, |target| target.scene.extent),
            };
            let group_start = self.scratch.views.len();
            let mut started = false;
            let mut prepass_started = false;
            while cursor < self.scratch.order.len() {
                let view_index = self.scratch.order[cursor];
                let view = &frame.views[view_index as usize];
                let same = match (view.target, target) {
                    (ViewTarget::Output, TargetRef::Output) => true,
                    (ViewTarget::Texture(handle), TargetRef::Texture(slot)) => {
                        handle.index() == slot
                    }
                    _ => false,
                };
                if !same {
                    break;
                }
                cursor += 1;
                self.plan_view(
                    frame,
                    view,
                    view_index,
                    target,
                    target_extent,
                    &mut started,
                    &mut prepass_started,
                    &mut lists_used,
                    tested_line_count,
                    &mut repairs,
                    stats,
                );
            }
            if self.scratch.views.len() == group_start {
                continue;
            }
            // Resolve the group's scene colour to its target, then overlays.
            let group_view = u16::try_from(group_start).unwrap_or(u16::MAX);
            if target == TargetRef::Output && frame.post.is_some() {
                self.scratch.post_view = Some(group_view);
                self.scratch.passes.push(PassPlan::Post);
            } else {
                let resolve_list = self.take_list(&mut lists_used);
                self.scratch.passes.push(PassPlan::Resolve {
                    list: resolve_list,
                    target,
                });
                self.scratch.plan.push(Planned::Resolve {
                    list: resolve_list,
                    view: group_view,
                    target,
                });
            }
            let overlay_list = self.take_list(&mut lists_used);
            self.scratch.passes.push(PassPlan::Overlay {
                list: overlay_list,
                target,
            });
            let surface = if target == TargetRef::Output {
                Surface::Output
            } else {
                Surface::Texture
            };
            // A billboard showing this very target would sample the
            // image it is being drawn onto; it is left out.
            let own_texture = match target {
                TargetRef::Output => None,
                TargetRef::Texture(slot) => self
                    .targets
                    .slot(slot as usize)
                    .map(|target| target.texture),
            };
            for view_slot in group_start..self.scratch.views.len() {
                let info = self.scratch.views[view_slot];
                let view = &frame.views[info.index as usize];
                let slot = u16::try_from(view_slot).unwrap_or(u16::MAX);
                if view.debug {
                    if overlay_line_count > 0 {
                        self.scratch.plan.push(Planned::Lines {
                            list: overlay_list,
                            view: slot,
                            first: tested_line_count,
                            count: overlay_line_count,
                            surface,
                        });
                    }
                    // Overlay billboards keep their list order; neighbours
                    // that share a texture and blend mode share a draw.
                    let mut open: Option<BillboardRun> = None;
                    for (index, billboard) in frame.billboards.iter().enumerate() {
                        if billboard.depth != DebugDepth::Overlay
                            || !self.scratch.billboard_ok[index]
                            || billboard.layers & view.layers == 0
                            || (billboard.texture.is_some() && billboard.texture == own_texture)
                        {
                            continue;
                        }
                        let record = self.push_billboard(billboard);
                        let index = u32::try_from(index).unwrap_or(u32::MAX);
                        match open.as_mut() {
                            Some(run)
                                if billboards_batch(
                                    &frame.billboards[run.first_billboard as usize],
                                    billboard,
                                ) && run.first_record + run.count == record =>
                            {
                                run.count += 1;
                            }
                            _ => {
                                if let Some(run) = open.take() {
                                    self.scratch.plan.push(Planned::Billboards {
                                        list: overlay_list,
                                        run,
                                        surface,
                                        depth: 0.0,
                                    });
                                }
                                open = Some(BillboardRun {
                                    view: slot,
                                    first_billboard: index,
                                    first_record: record,
                                    count: 1,
                                });
                            }
                        }
                    }
                    if let Some(run) = open {
                        self.scratch.plan.push(Planned::Billboards {
                            list: overlay_list,
                            run,
                            surface,
                            depth: 0.0,
                        });
                    }
                }
                self.scratch.plan.push(Planned::Extension {
                    list: overlay_list,
                    view: slot,
                    phase: Phase::Overlay,
                });
            }
        }
        // A frame with no view on the output still owes it a picture.
        if !self
            .scratch
            .views
            .iter()
            .any(|info| info.target == TargetRef::Output)
        {
            self.scratch.passes.push(PassPlan::ClearOutput);
        }
        // Lists beyond those used this frame stay allocated but empty.
        for list in &mut self.draw_lists[lists_used..] {
            list.clear();
        }
        stats.values_sanitized = stats.values_sanitized.saturating_add(repairs.0);
        Ok(())
    }

    /// Plans one view: its shadows, lights, clusters, globals and scene
    /// passes. A view that cannot be drawn is counted and left out.
    #[expect(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "one view, in the order it is drawn"
    )]
    fn plan_view(
        &mut self,
        frame: &Frame,
        view: &View,
        view_index: u32,
        target: TargetRef,
        target_extent: Extent,
        started: &mut bool,
        prepass_started: &mut bool,
        lists_used: &mut usize,
        tested_line_count: u32,
        repairs: &mut Repairs,
        stats: &mut FrameStats,
    ) {
        if !sanitize::finite_mat(&view.view)
            || !sanitize::finite_mat(&view.projection)
            || view.viewport.iter().any(|value| !value.is_finite())
        {
            stats.views_invalid += 1;
            return;
        }
        #[expect(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "pixel rectangles are clamped to the target before conversion"
        )]
        let pixels = {
            let (width, height) = (target_extent.width as f32, target_extent.height as f32);
            let x0 = (view.viewport[0].clamp(0.0, 1.0) * width).round() as u32;
            let y0 = (view.viewport[1].clamp(0.0, 1.0) * height).round() as u32;
            let x1 = ((view.viewport[0] + view.viewport[2]).clamp(0.0, 1.0) * width).round() as u32;
            let y1 =
                ((view.viewport[1] + view.viewport[3]).clamp(0.0, 1.0) * height).round() as u32;
            [x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)]
        };
        if pixels[2] == 0 || pixels[3] == 0 {
            // Nothing to draw into; not a fault.
            return;
        }
        let Some(basis) = ViewBasis::new(&view.view, &view.projection) else {
            stats.views_invalid += 1;
            return;
        };
        let exposure = repairs.range(view.exposure, 0.0, MAX_RADIANCE, 1.0);
        // A view-projection with a negative determinant mirrors the scene
        // (a reflection camera), which reverses every triangle's winding.
        let reversed = basis.view_projection.determinant() < 0.0;
        let planes = CullPlanes::new(&basis.view_projection);
        let full_target = pixels == [0, 0, target_extent.width, target_extent.height];
        let rect = self.push_rect(pixels);
        let globals_index =
            u32::try_from(self.streams.globals.len() / (GLOBALS_FLOATS * 4)).unwrap_or(0);
        #[expect(clippy::cast_precision_loss, reason = "pixel sizes and a small index")]
        let (pixels_per_metre, globals_float) = (
            pixels[3] as f32 * 0.5 * view.projection.cols[1].y.abs(),
            globals_index as f32,
        );
        let debug_view = match view.debug_view {
            DebugView::Shaded => 0.0,
            DebugView::BaseColor => 1.0,
            DebugView::Normals => 2.0,
            DebugView::Roughness => 3.0,
            DebugView::Metallic => 4.0,
            DebugView::Lighting => 5.0,
            DebugView::LightCount => 6.0,
            DebugView::Cascades => 7.0,
        };
        let seconds = self.scratch.time;
        let pass = self.push_pass(
            &basis.view_projection,
            Some(&basis),
            pixels,
            pixels_per_metre,
            [
                seconds,
                globals_float,
                debug_view,
                if reversed { 1.0 } else { 0.0 },
            ],
        );

        // Local-light shadows for this view: the nearest shadow-casting
        // lights that reach into what this camera sees. Chosen per view,
        // so a second camera elsewhere cannot take them away.
        let light_count = self.scratch.lights.len();
        self.scratch.light_shadow.clear();
        self.scratch.light_shadow.resize(light_count, -1);
        self.scratch.picks.clear();
        if view.shadows {
            for index in 0..light_count {
                let cluster = self.scratch.cluster_lights[index];
                let casts = match self.scratch.lights[index] {
                    Light::Point(point) => point.shadows.is_some(),
                    Light::Spot(spot) => spot.shadows.is_some(),
                };
                if casts
                    && self.scratch.light_layers[index] & view.layers != 0
                    && planes.intersects_sphere(cluster.position, cluster.range)
                {
                    self.scratch.picks.push(ShadowPick {
                        score: (cluster.position - basis.position).length() - cluster.range,
                        light: u32::try_from(index).unwrap_or(u32::MAX),
                    });
                }
            }
        }
        self.scratch
            .picks
            .sort_unstable_by(|a, b| a.score.total_cmp(&b.score).then(a.light.cmp(&b.light)));
        let tiles_total = self.local_tiles * self.local_tiles;
        let local_atlas = self.local_shadow_map.extent().width;
        let tile_size = (local_atlas / self.local_tiles).max(1);
        #[expect(clippy::cast_precision_loss, reason = "atlas sizes are far below 2^24")]
        let (local_texel, guard) = (1.0 / local_atlas as f32, 2.5 / tile_size as f32);
        let mut next_tile = 0_u32;
        let mut local_list = None;
        let pick_count = self
            .scratch
            .picks
            .len()
            .min(self.desc.max_local_shadows as usize);
        for pick_index in 0..pick_count {
            let light_index = self.scratch.picks[pick_index].light as usize;
            let (matrices, count, shadows, layers): ([Mat4; 6], u32, _, u32) =
                match self.scratch.lights[light_index] {
                    Light::Spot(spot) => {
                        let matrix = spot_shadow_matrix(
                            spot.position,
                            spot.direction,
                            spot.outer_angle,
                            spot.range,
                        );
                        ([matrix; 6], 1, spot.shadows, spot.layers)
                    }
                    Light::Point(point) => (
                        point_shadow_matrices(point.position, point.range, guard),
                        6,
                        point.shadows,
                        point.layers,
                    ),
                };
            let Some(shadows) = shadows else { continue };
            if next_tile + count > tiles_total {
                continue;
            }
            let list = if let Some(list) = local_list {
                list
            } else {
                let list = self.take_list(lists_used);
                self.scratch.passes.push(PassPlan::LocalShadows { list });
                local_list = Some(list);
                list
            };
            let first_view = self.streams.shadow_views.len() / (SHADOW_VIEW_FLOATS * 4);
            self.scratch.light_shadow[light_index] = i32::try_from(first_view).unwrap_or(-1);
            for matrix in matrices.iter().take(count as usize) {
                let tile = next_tile;
                next_tile += 1;
                let transform = atlas_tile_transform(tile, self.local_tiles);
                let tile_pixels = atlas_tile_pixels(tile, self.local_tiles, local_atlas);
                let mut record = [0.0_f32; SHADOW_VIEW_FLOATS];
                record[..16].copy_from_slice(&to_array(&atlas_matrix(matrix, transform)));
                record[16..20].copy_from_slice(&[
                    transform[2] - transform[0],
                    transform[3] - transform[1],
                    transform[2] + transform[0],
                    transform[3] + transform[1],
                ]);
                record[20..24].copy_from_slice(&[
                    shadows.constant_bias,
                    shadows.normal_bias,
                    shadows.softness,
                    local_texel,
                ]);
                self.streams.shadow_views.push_f32(&record);
                let tile_rect = self.push_rect(tile_pixels);
                let tile_pass =
                    self.push_pass(matrix, None, tile_pixels, 1.0, [seconds, 0.0, 0.0, 0.0]);
                let tile_planes = CullPlanes::new(matrix);
                self.emit_casters(
                    &tile_planes,
                    layers & view.layers,
                    list,
                    tile_rect,
                    tile_pass,
                    stats,
                );
            }
            stats.local_shadows += 1;
        }

        // This view's light records: the frame's lights with this view's
        // shadow assignments.
        let light_base = u32::try_from(self.streams.lights.len() / (LIGHT_FLOATS * 4)).unwrap_or(0);
        for index in 0..light_count {
            let shadow_view = self.scratch.light_shadow[index];
            #[expect(
                clippy::cast_precision_loss,
                reason = "a small index stored for the shader"
            )]
            let record = match self.scratch.lights[index] {
                Light::Point(point) => [
                    point.position.x,
                    point.position.y,
                    point.position.z,
                    point.range,
                    point.color[0] * point.intensity,
                    point.color[1] * point.intensity,
                    point.color[2] * point.intensity,
                    0.0,
                    0.0,
                    -1.0,
                    0.0,
                    -2.0,
                    0.0,
                    shadow_view as f32,
                    point.shadows.map_or(0.0, |shadows| shadows.strength),
                    0.0,
                ],
                Light::Spot(spot) => {
                    let cos_outer = spot.outer_angle.cos();
                    let cos_inner = spot.inner_angle.cos();
                    [
                        spot.position.x,
                        spot.position.y,
                        spot.position.z,
                        spot.range,
                        spot.color[0] * spot.intensity,
                        spot.color[1] * spot.intensity,
                        spot.color[2] * spot.intensity,
                        1.0,
                        spot.direction.x,
                        spot.direction.y,
                        spot.direction.z,
                        cos_outer,
                        1.0 / (cos_inner - cos_outer).max(1.0e-4),
                        shadow_view as f32,
                        spot.shadows.map_or(0.0, |shadows| shadows.strength),
                        0.0,
                    ]
                }
            };
            self.streams.lights.push_f32(&record);
        }

        // Sun shadows for this view.
        let sun = self.scratch.sun;
        let mut cascades = [Cascade::default(); MAX_CASCADES];
        let mut cascade_count = 0;
        let sun_shadows = sun.and_then(|sun| sun.shadows).filter(|_| view.shadows);
        let atlas_size = self.sun_shadow_map.extent().width;
        if let (Some(sun), Some(shadows)) = (sun, sun_shadows) {
            let settings = CascadeSettings {
                count: shadows.cascades,
                distance: shadows.distance,
                split_lambda: shadows.split_lambda,
                map_size: self.desc.shadow_map_size,
                caster_extrusion: shadows.caster_extrusion,
            };
            cascade_count = fit_cascades(&basis, sun.direction, &settings, &mut cascades);
            let list = self.take_list(lists_used);
            self.scratch.passes.push(PassPlan::SunShadows { list });
            for (index, cascade) in cascades.iter().enumerate().take(cascade_count as usize) {
                let tile_pixels =
                    atlas_tile_pixels(u32::try_from(index).unwrap_or(0), 2, atlas_size);
                let tile_rect = self.push_rect(tile_pixels);
                let cascade_pass = self.push_pass(
                    &cascade.view_projection,
                    None,
                    tile_pixels,
                    1.0,
                    [seconds, globals_float, 0.0, 0.0],
                );
                self.emit_casters(
                    &cascade.planes,
                    view.layers,
                    list,
                    tile_rect,
                    cascade_pass,
                    stats,
                );
                stats.shadow_cascades += 1;
            }
        }

        // Clusters for this view.
        self.scratch.view_lights.clear();
        let mut reach = basis.near * 2.0;
        for (light, layers) in self
            .scratch
            .cluster_lights
            .iter()
            .zip(&self.scratch.light_layers)
        {
            let mut light = *light;
            if layers & view.layers == 0 {
                light.range = 0.0;
            } else {
                reach = reach.max(basis.depth_of(light.position) + light.range);
            }
            self.scratch.view_lights.push(light);
        }
        stats.lights_visible += self
            .clusters
            .build(&basis, reach, &self.scratch.view_lights);
        let cluster = self.clusters.params();
        let cell_base = u32::try_from(self.streams.cells.len() / 8).unwrap_or(0);
        let index_base = u32::try_from(self.streams.indices.len() / 4).unwrap_or(0);
        debug_assert_eq!(self.clusters.cells().len(), CLUSTER_CELLS);
        self.streams
            .cells
            .push_u32(self.clusters.cells().as_flattened());
        if !self.clusters.indices().is_empty() {
            self.streams.indices.push_u32(self.clusters.indices());
        }

        // Globals.
        let environment = self.scratch.environment;
        let mut g = [0.0_f32; GLOBALS_FLOATS];
        if let Some(sun) = sun {
            let towards = -sun.direction;
            set_row(&mut g, 0, [towards.x, towards.y, towards.z, 1.0]);
            let strength = sun_shadows.map_or(0.0, |shadows| shadows.strength);
            set_row(
                &mut g,
                1,
                [
                    (sun.color[0] * sun.illuminance).min(MAX_RADIANCE),
                    (sun.color[1] * sun.illuminance).min(MAX_RADIANCE),
                    (sun.color[2] * sun.illuminance).min(MAX_RADIANCE),
                    strength,
                ],
            );
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "at most four cascades; atlas sizes far below 2^24"
        )]
        let (sun_texel, cascades_float) = (1.0 / atlas_size as f32, cascade_count as f32);
        if let Some(shadows) = sun_shadows {
            set_row(
                &mut g,
                2,
                [
                    shadows.tint[0],
                    shadows.tint[1],
                    shadows.tint[2],
                    cascades_float,
                ],
            );
            let mut far = [f32::MAX; 4];
            for (slot, cascade) in far.iter_mut().zip(&cascades).take(cascade_count as usize) {
                *slot = cascade.far_depth;
            }
            set_row(&mut g, 3, far);
            set_row(
                &mut g,
                4,
                [
                    shadows.constant_bias,
                    shadows.slope_bias,
                    shadows.normal_bias,
                    shadows.softness,
                ],
            );
            let end = cascades[(cascade_count.max(1) - 1) as usize].far_depth;
            let fade = (end * shadows.fade).max(1.0e-3);
            set_row(&mut g, 5, [end - fade, 1.0 / fade, sun_texel, local_texel]);
            for (index, cascade) in cascades.iter().enumerate().take(cascade_count as usize) {
                let tile = atlas_tile_transform(u32::try_from(index).unwrap_or(0), 2);
                let matrix = to_array(&atlas_matrix(&cascade.view_projection, tile));
                g[(6 + index * 4) * 4..(10 + index * 4) * 4].copy_from_slice(&matrix);
                set_row(
                    &mut g,
                    22 + index,
                    [
                        tile[2] - tile[0],
                        tile[3] - tile[1],
                        tile[2] + tile[0],
                        tile[3] + tile[1],
                    ],
                );
                set_row(
                    &mut g,
                    26 + index,
                    [cascade.texel_size, cascade.depth_range, 0.0, 0.0],
                );
            }
        } else {
            set_row(&mut g, 5, [0.0, 1.0, sun_texel, local_texel]);
        }
        for (index, coefficient) in ambient_coefficients(&environment.ambient)
            .iter()
            .enumerate()
        {
            set_row(
                &mut g,
                30 + index,
                [coefficient[0], coefficient[1], coefficient[2], 0.0],
            );
        }
        let fog = &environment.fog;
        set_row(
            &mut g,
            39,
            [fog.color[0], fog.color[1], fog.color[2], fog.max_opacity],
        );
        let mode = match fog.mode {
            FogMode::Off => 0.0,
            FogMode::Linear => 1.0,
            FogMode::Exponential => 2.0,
            FogMode::ExponentialSquared => 3.0,
        };
        set_row(&mut g, 40, [mode, fog.start, fog.end, fog.density]);
        if let Some(height) = fog.height {
            set_row(
                &mut g,
                41,
                [1.0, height.base, height.falloff, height.density],
            );
        }
        let scatter = sun.map_or([0.0; 3], |sun| {
            let amount = fog.sun_scatter;
            [
                sun.color[0] * amount,
                sun.color[1] * amount,
                sun.color[2] * amount,
            ]
        });
        set_row(
            &mut g,
            42,
            [
                scatter[0],
                scatter[1],
                scatter[2],
                if fog.affect_sky { 1.0 } else { 0.0 },
            ],
        );
        set_row(
            &mut g,
            43,
            [
                cluster.z_scale,
                cluster.z_bias,
                if cluster.logarithmic { 1.0 } else { 0.0 },
                environment.ambient_intensity,
            ],
        );
        set_row(
            &mut g,
            44,
            [
                f32::from_bits(cell_base),
                f32::from_bits(index_base),
                f32::from_bits(light_base),
                0.0,
            ],
        );
        // A view that starts from a colour starts from its alpha too; the
        // output target is opaque, a render target keeps it.
        let (sky, clear_alpha) = match view.clear {
            ViewClear::Color(color) => {
                let color = repairs.color_alpha(color);
                let alpha = if target == TargetRef::Output {
                    1.0
                } else {
                    color[3]
                };
                (Sky::Color([color[0], color[1], color[2]]), alpha)
            }
            ViewClear::Sky | ViewClear::Keep => (environment.sky, 1.0),
        };
        match sky {
            Sky::Color(color) => {
                set_row(&mut g, 45, [color[0], color[1], color[2], 0.0]);
                set_row(&mut g, 46, [0.0, 0.0, 0.0, clear_alpha]);
            }
            Sky::Gradient {
                zenith,
                horizon,
                ground,
                horizon_sharpness,
                sun_disc,
            } => {
                set_row(&mut g, 45, [zenith[0], zenith[1], zenith[2], 1.0]);
                set_row(
                    &mut g,
                    46,
                    [horizon[0], horizon[1], horizon[2], horizon_sharpness],
                );
                set_row(&mut g, 47, [ground[0], ground[1], ground[2], 1.0]);
                if let Some(disc) = sun_disc {
                    set_row(
                        &mut g,
                        48,
                        [disc.angular_radius.cos(), disc.intensity, disc.glow, 0.0],
                    );
                } else {
                    set_row(&mut g, 48, [2.0, 0.0, 0.0, 0.0]);
                }
            }
            Sky::Cube {
                intensity,
                rotation_y,
                ..
            } => {
                set_row(&mut g, 45, [0.0, 0.0, 0.0, 2.0]);
                set_row(&mut g, 47, [0.0, 0.0, 0.0, intensity]);
                set_row(&mut g, 48, [2.0, 0.0, 0.0, rotation_y]);
            }
            Sky::Equirect {
                intensity,
                rotation_y,
                ..
            } => {
                set_row(&mut g, 45, [0.0, 0.0, 0.0, 3.0]);
                set_row(&mut g, 47, [0.0, 0.0, 0.0, intensity]);
                set_row(&mut g, 48, [2.0, 0.0, 0.0, rotation_y]);
            }
        }
        self.streams.globals.push_f32(&g);

        let encode = match target {
            TargetRef::Output => needs_encode(self.desc.output_format),
            TargetRef::Texture(_) => false,
        };
        let slot = u16::try_from(self.scratch.views.len()).unwrap_or(u16::MAX);
        let context = ViewContext {
            view: view.view,
            projection: view.projection,
            view_projection: basis.view_projection,
            inverse_view: basis.inverse_view,
            camera_position: basis.position,
            camera_right: basis.right,
            camera_up: basis.up,
            camera_forward: basis.forward,
            target_size: [target_extent.width, target_extent.height],
            viewport: pixels,
            layers: view.layers,
            view_index,
            sequence: u32::from(slot),
            time: seconds,
            exposure,
            sun_direction: sun.map_or(Vec3::ZERO, |sun| sun.direction),
            sun_color: sun.map_or([0.0; 3], |sun| {
                [
                    sun.color[0] * sun.illuminance,
                    sun.color[1] * sun.illuminance,
                    sun.color[2] * sun.illuminance,
                ]
            }),
            ambient: {
                let average = ambient_coefficients(&environment.ambient)[0];
                let scale = environment.ambient_intensity;
                [average[0] * scale, average[1] * scale, average[2] * scale]
            },
        };
        self.scratch.views.push(ViewInfo {
            index: view_index,
            target,
            basis,
            rect,
            pass,
            context,
            encode,
            exposure,
        });
        stats.views += 1;

        // Visible draws: opaque sorted by state then front to back,
        // transparent after them, farthest first.
        let sort_far = if basis.far.is_finite() {
            basis.far
        } else {
            1000.0
        };
        let winding_of = |resolved: &Resolved| usize::from(resolved.mirrored != reversed);
        self.scratch.items.clear();
        for (index, resolved) in self.scratch.resolved.iter().enumerate() {
            if resolved.layers & view.layers == 0 || !planes.intersects_aabb(&resolved.bounds) {
                stats.draws_culled += 1;
                continue;
            }
            let depth = basis.depth_of(resolved.centre);
            let key = if resolved.transparent {
                #[expect(
                    clippy::cast_sign_loss,
                    reason = "offset into the positive range first"
                )]
                let bias = (i32::from(resolved.sort_bias) + 32_768) as u64;
                (1 << 63)
                    | (bias << 24)
                    | (16_777_215 - depth_bits(depth + resolved.radius, sort_far))
            } else {
                (u64::from(resolved.lit[winding_of(resolved)] & 0x7F) << 56)
                    | (u64::from(resolved.material & 0xFFFF) << 40)
                    | (u64::from(resolved.mesh & 0xFFFF) << 24)
                    | depth_bits(depth, sort_far)
            };
            self.scratch.items.push(PassItem {
                key,
                resolved: u32::try_from(index).unwrap_or(u32::MAX),
                depth,
            });
        }
        self.scratch.items.sort_unstable_by_key(|item| item.key);
        let all = self.scratch.items.len();
        let opaque_count = self
            .scratch
            .items
            .partition_point(|item| item.key >> 63 == 0);

        let first_in_target = !*started;
        // Prepass: opaque surfaces only, depth and normals. The first pass
        // of a target clears; a later view resets only its own rectangle,
        // so what earlier views left in the rest of the images stays.
        if view.prepass {
            let list = self.take_list(lists_used);
            let clear_normals = !*prepass_started;
            *prepass_started = true;
            self.scratch.passes.push(PassPlan::Prepass {
                list,
                target,
                clear_depth: first_in_target,
                clear_normals,
            });
            if !(first_in_target && full_target) {
                self.scratch.plan.push(Planned::Sky {
                    list,
                    view: slot,
                    how: SkyDraw::Prepass,
                });
            }
            self.emit(
                0..opaque_count,
                list,
                rect,
                pass,
                Emit::Prepass,
                reversed,
                stats,
            );
        }

        // Scene pass.
        let list = self.take_list(lists_used);
        self.scratch.passes.push(PassPlan::Scene {
            list,
            target,
            clear: first_in_target,
            load_depth: view.prepass || !first_in_target,
        });
        *started = true;
        // A view that does not own the whole freshly cleared target
        // resets its own rectangle before drawing; one with a prepass
        // already has its depth.
        let owns_fresh_target = first_in_target && full_target;
        let background_first = !owns_fresh_target && !view.prepass;
        if background_first {
            self.scratch.plan.push(Planned::Sky {
                list,
                view: slot,
                how: if matches!(view.clear, ViewClear::Keep) {
                    SkyDraw::DepthOnly
                } else {
                    SkyDraw::Clear
                },
            });
        }
        self.emit(
            0..opaque_count,
            list,
            rect,
            pass,
            Emit::Lit,
            reversed,
            stats,
        );
        self.scratch.plan.push(Planned::Extension {
            list,
            view: slot,
            phase: Phase::Opaque,
        });
        if !background_first && !matches!(view.clear, ViewClear::Keep) {
            self.scratch.plan.push(Planned::Sky {
                list,
                view: slot,
                how: SkyDraw::Behind,
            });
        }
        // Everything blended goes into a second pass over the same
        // images with depth attached read-only: nothing in it writes
        // depth, and its draws may sample the scene depth (soft edges
        // where a particle or a water surface meets the opaque scene).
        let list = self.take_list(lists_used);
        self.scratch
            .passes
            .push(PassPlan::Transparent { list, target });
        self.emit(
            opaque_count..all,
            list,
            rect,
            pass,
            Emit::Lit,
            reversed,
            stats,
        );
        if view.debug {
            // Depth-tested billboards join the transparent queue one by
            // one, farthest first; their records are written in that
            // order so neighbours in the sorted queue can share a draw.
            self.scratch.billboard_order.clear();
            for (index, billboard) in frame.billboards.iter().enumerate() {
                if billboard.depth == DebugDepth::Tested
                    && self.scratch.billboard_ok[index]
                    && billboard.layers & view.layers != 0
                {
                    self.scratch.billboard_order.push((
                        basis.depth_of(billboard.position),
                        u32::try_from(index).unwrap_or(u32::MAX),
                    ));
                }
            }
            self.scratch
                .billboard_order
                .sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
            for at in 0..self.scratch.billboard_order.len() {
                let (depth, index) = self.scratch.billboard_order[at];
                let record = self.push_billboard(&frame.billboards[index as usize]);
                self.scratch.plan.push(Planned::Billboards {
                    list,
                    run: BillboardRun {
                        view: slot,
                        first_billboard: index,
                        first_record: record,
                        count: 1,
                    },
                    surface: Surface::Scene,
                    depth,
                });
            }
        }
        self.scratch.plan.push(Planned::Extension {
            list,
            view: slot,
            phase: Phase::Transparent,
        });
        self.scratch.plan.push(Planned::FlushTransparent { list });
        if view.debug && tested_line_count > 0 {
            self.scratch.plan.push(Planned::Lines {
                list,
                view: slot,
                first: 0,
                count: tested_line_count,
                surface: Surface::Scene,
            });
        }
    }

    /// Step two: flush the streams and point the bind groups at them.
    #[expect(
        clippy::too_many_lines,
        reason = "one step of the frame, kept in the order it runs"
    )]
    fn bind(&mut self, frame: &Frame, materials_replaced: bool) -> Result<(), RenderError> {
        let black_cube = self.black_cube();
        let black = self.black_texture();
        // Billboards that name their own sampler need a bind group of
        // their own, made the first time the pair is seen. One with no
        // texture shows plain white through it, as it is drawn.
        let white = self.white_texture();
        for billboard in &frame.billboards {
            if let Some(sampler) = billboard.sampler {
                self.ensure_billboard_group(billboard.texture.unwrap_or(white), sampler)?;
            }
        }
        let device = &self.device;
        let streams = &mut self.streams;
        let mut scene_grew = materials_replaced;
        for stream in [
            &mut streams.passes,
            &mut streams.instances,
            &mut streams.draw_indices,
            &mut streams.joints,
            &mut streams.materials,
        ] {
            scene_grew |= stream.prepare(device)?;
        }
        let mut lighting_grew = false;
        for stream in [
            &mut streams.globals,
            &mut streams.lights,
            &mut streams.cells,
            &mut streams.indices,
            &mut streams.shadow_views,
        ] {
            lighting_grew |= stream.prepare(device)?;
        }
        streams.lines.prepare(device)?;
        streams.billboards.prepare(device)?;

        if scene_grew || self.scene_group.is_none() {
            self.scene_group = Some(device.create_bind_group(
                &self.layouts.scene,
                &[
                    BindEntry::storage(
                        0,
                        streams.passes.buffer(),
                        0,
                        streams.passes.buffer().capacity(),
                    ),
                    BindEntry::storage(
                        1,
                        streams.instances.buffer(),
                        0,
                        streams.instances.buffer().capacity(),
                    ),
                    BindEntry::storage(
                        2,
                        streams.joints.buffer(),
                        0,
                        streams.joints.buffer().capacity(),
                    ),
                    BindEntry::storage_static(
                        3,
                        &self.material_buffer,
                        0,
                        self.material_buffer.len(),
                    ),
                    BindEntry::storage(
                        4,
                        streams.draw_indices.buffer(),
                        0,
                        streams.draw_indices.buffer().capacity(),
                    ),
                    BindEntry::storage(
                        5,
                        streams.materials.buffer(),
                        0,
                        streams.materials.buffer().capacity(),
                    ),
                ],
            )?);
        }

        let (cube, panorama) = match frame.environment.sky {
            Sky::Cube { texture, .. } => (texture, TextureHandle::INVALID),
            Sky::Equirect { texture, .. } => (TextureHandle::INVALID, texture),
            Sky::Color(_) | Sky::Gradient { .. } => {
                (TextureHandle::INVALID, TextureHandle::INVALID)
            }
        };
        if lighting_grew || self.lighting_group.is_none() || self.lighting_sky != (cube, panorama) {
            let cube_image = self
                .textures
                .get(cube.index(), cube.generation())
                .filter(|texture| texture.cube)
                .or_else(|| {
                    self.textures
                        .get(black_cube.index(), black_cube.generation())
                })
                .map(|texture| &texture.image)
                .ok_or(RenderError::InvalidHandle("texture"))?;
            let panorama_image = self
                .textures
                .get(panorama.index(), panorama.generation())
                .filter(|texture| !texture.cube)
                .or_else(|| self.textures.get(black.index(), black.generation()))
                .map(|texture| &texture.image)
                .ok_or(RenderError::InvalidHandle("texture"))?;
            self.lighting_group = Some(device.create_bind_group(
                &self.layouts.lighting,
                &[
                    BindEntry::storage(
                        0,
                        streams.globals.buffer(),
                        0,
                        streams.globals.buffer().capacity(),
                    ),
                    BindEntry::storage(
                        1,
                        streams.lights.buffer(),
                        0,
                        streams.lights.buffer().capacity(),
                    ),
                    BindEntry::storage(
                        2,
                        streams.cells.buffer(),
                        0,
                        streams.cells.buffer().capacity(),
                    ),
                    BindEntry::storage(
                        3,
                        streams.indices.buffer(),
                        0,
                        streams.indices.buffer().capacity(),
                    ),
                    BindEntry::storage(
                        4,
                        streams.shadow_views.buffer(),
                        0,
                        streams.shadow_views.buffer().capacity(),
                    ),
                    BindEntry::image(5, &self.sun_shadow_map, &self.shadow_sampler),
                    BindEntry::image(6, &self.local_shadow_map, &self.shadow_sampler),
                    BindEntry::image(7, cube_image, &self.clamp_sampler),
                    BindEntry::image(8, panorama_image, &self.panorama_sampler),
                ],
            )?);
            self.lighting_sky = (cube, panorama);
        }

        // The post chain of the output target.
        let post_view = self
            .scratch
            .post_view
            .map(|slot| self.scratch.views[slot as usize]);
        if let (Some(settings), Some(info), Some(scene)) =
            (frame.post.as_ref(), post_view, self.output_scene.as_ref())
        {
            let view = &frame.views[info.index as usize];
            let stack = if let Some(stack) = self.post.as_mut() {
                stack
            } else {
                self.post_stale = true;
                self.post.insert(renew_post::PostStack::new(
                    device,
                    &renew_post::PostDesc::new(self.desc.output_format),
                )?)
            };
            if self.post_stale || self.post_normals != view.prepass {
                stack.bind(
                    &renew_post::PostInputs {
                        color: &scene.color,
                        depth: Some(&scene.depth),
                        normals: view.prepass.then_some(&scene.normals),
                        normal_space: renew_post::NormalSpace::World,
                    },
                    scene.extent,
                )?;
                self.post_stale = false;
                self.post_normals = view.prepass;
            }
            stack.prepare(
                device,
                settings,
                &renew_post::PostCamera {
                    projection: view.projection,
                    view: view.view,
                    previous_view_projection: self.previous_view_projection,
                },
                if frame.dt.is_finite() {
                    frame.dt.clamp(0.0, 10.0)
                } else {
                    0.0
                },
            )?;
            self.previous_view_projection = Some(info.basis.view_projection);
        } else {
            self.previous_view_projection = None;
        }
        Ok(())
    }

    /// Step three: turn the plan into device draws.
    #[expect(
        clippy::too_many_lines,
        reason = "one match over the kinds of planned draw"
    )]
    fn build(
        &mut self,
        frame: &Frame,
        extensions: &mut [&mut dyn RenderExtension],
        stats: &mut FrameStats,
    ) -> Result<(), RenderError> {
        let (Some(scene_group), Some(lighting_group)) =
            (self.scene_group.as_ref(), self.lighting_group.as_ref())
        else {
            return Ok(());
        };
        let default_material = self.default_material();
        let Some(default_textures) = self
            .materials
            .get(default_material.index(), default_material.generation())
            .map(|material| &material.textures)
        else {
            return Ok(());
        };
        let white = self.white_texture();
        let scratch = &mut self.scratch;
        let mut prepared_view = usize::MAX;
        for step in &scratch.plan {
            match *step {
                Planned::Mesh(planned) => {
                    let (Some(mesh), Some(material)) = (
                        self.meshes.slot(planned.mesh as usize),
                        self.materials.slot(planned.material as usize),
                    ) else {
                        continue;
                    };
                    let Some((_, pipeline)) = self.pipelines.get(planned.pipeline as usize) else {
                        continue;
                    };
                    let (viewport, scissor) = scratch.rects[planned.rect as usize];
                    let mut draw = Draw::new(pipeline).bind(0, scene_group);
                    if planned.groups >= 2 {
                        draw = draw.bind(1, &material.textures);
                    }
                    if planned.groups >= 3 {
                        draw = draw.bind(2, lighting_group);
                    }
                    let draw = draw
                        .mesh(&mesh.mesh)
                        .indices(planned.first_index, planned.index_count)
                        .instances(planned.first_instance, planned.instances)
                        .viewport(viewport)
                        .scissor(scissor);
                    let push = [planned.pass, 0, 0, 0];
                    match planned.sorted {
                        Some((depth, bias)) => {
                            let mut bytes_out = [0_u8; 128];
                            bytes_out[..16].copy_from_slice(bytes::of_u32(&push));
                            scratch.queue.push(QueuedDraw {
                                depth,
                                bias,
                                draw: Some(draw),
                                run: None,
                                push: bytes_out,
                                push_len: 16,
                                sequence: 0,
                            });
                        }
                        None => self.draw_lists[planned.list as usize]
                            .push_with(draw, bytes::of_u32(&push)),
                    }
                }
                Planned::Sky { list, view, how } => {
                    let info = &scratch.views[view as usize];
                    let (viewport, scissor) = scratch.rects[info.rect as usize];
                    let push = [info.pass, 0, 0, 0];
                    let draw = match how {
                        SkyDraw::Prepass => Draw::new(&self.fixed.prepass_clear),
                        SkyDraw::Behind | SkyDraw::Clear | SkyDraw::DepthOnly => {
                            let pipeline = match how {
                                SkyDraw::Behind => &self.fixed.sky,
                                SkyDraw::Clear => &self.fixed.sky_clear,
                                _ => &self.fixed.depth_clear,
                            };
                            Draw::new(pipeline)
                                .bind(0, scene_group)
                                .bind(1, default_textures)
                                .bind(2, lighting_group)
                        }
                    };
                    let draw = draw.vertices(0, 3).viewport(viewport).scissor(scissor);
                    stats.draw_calls += 1;
                    if how == SkyDraw::Prepass {
                        self.draw_lists[list as usize].push(draw);
                    } else {
                        self.draw_lists[list as usize].push_with(draw, bytes::of_u32(&push));
                    }
                }
                Planned::Extension { list, view, phase } => {
                    let info = &scratch.views[view as usize];
                    let (viewport, scissor) = scratch.rects[info.rect as usize];
                    if prepared_view != view as usize && phase != Phase::Overlay {
                        // Views are visited in order; the first step that
                        // names a view prepares the extensions for it.
                        prepared_view = view as usize;
                        let scene = match info.target {
                            TargetRef::Output => self.output_scene.as_ref(),
                            TargetRef::Texture(slot) => {
                                self.targets.slot(slot as usize).map(|target| &target.scene)
                            }
                        };
                        for extension in extensions.iter_mut() {
                            if let Some(scene) = scene {
                                extension.scene_depth(
                                    &self.device,
                                    &SceneDepth {
                                        image: &scene.depth,
                                        extent: scene.extent,
                                        target: frame.views[info.index as usize].target,
                                        generation: scene.generation,
                                    },
                                )?;
                            }
                            extension.prepare(&self.device, &info.context)?;
                        }
                    }
                    for extension in extensions.iter_mut() {
                        let mut out = PhaseItems {
                            list: &mut self.draw_lists[list as usize],
                            sorted: (phase == Phase::Transparent).then_some(&mut scratch.queue),
                            viewport,
                            scissor,
                            count: &mut stats.extension_draws,
                        };
                        extension.contribute(phase, &info.context, &mut out);
                    }
                }
                Planned::FlushTransparent { list } => {
                    // Farthest first; ties keep the order they were queued in.
                    for (sequence, queued) in scratch.queue.iter_mut().enumerate() {
                        queued.sequence = u32::try_from(sequence).unwrap_or(u32::MAX);
                    }
                    scratch.queue.sort_unstable_by(|a, b| {
                        a.bias
                            .cmp(&b.bias)
                            .then(b.depth.total_cmp(&a.depth))
                            .then(a.sequence.cmp(&b.sequence))
                    });
                    // Billboards that end up next to each other in the
                    // order, share a texture and blend mode and follow
                    // each other in the stream are drawn as one.
                    let mut open: Option<BillboardRun> = None;
                    let mut flush = |run: Option<BillboardRun>, lists: &mut Vec<DrawList>| {
                        let Some(run) = run else { return };
                        let info = &scratch.views[run.view as usize];
                        let (viewport, scissor) = scratch.rects[info.rect as usize];
                        let Some(billboard) = frame.billboards.get(run.first_billboard as usize)
                        else {
                            return;
                        };
                        let Some(group) = billboard_group_in(
                            &self.textures,
                            &self.billboard_groups,
                            billboard.texture.unwrap_or(white),
                            billboard.sampler,
                        ) else {
                            return;
                        };
                        let additive = u32::from(billboard.blend == BillboardBlend::Additive);
                        let draw = Draw::new(&self.fixed.billboards_scene)
                            .bind(0, scene_group)
                            .bind(1, group)
                            .bind(2, lighting_group)
                            .vertex_stream(
                                0,
                                self.streams.billboards.buffer(),
                                run.first_record * BILLBOARD_RECORD_BYTES,
                            )
                            .vertices(0, 6)
                            .instances(0, run.count)
                            .viewport(viewport)
                            .scissor(scissor);
                        stats.draw_calls += 1;
                        lists[list as usize]
                            .push_with(draw, bytes::of_u32(&[info.pass, additive, 0, 0]));
                    };
                    for queued in scratch.queue.drain(..) {
                        match (queued.run, queued.draw) {
                            (Some(run), _) => {
                                let joins = open.as_ref().is_some_and(|have| {
                                    have.view == run.view
                                        && have.first_record + have.count == run.first_record
                                        && frame
                                            .billboards
                                            .get(have.first_billboard as usize)
                                            .zip(frame.billboards.get(run.first_billboard as usize))
                                            .is_some_and(|(a, b)| billboards_batch(a, b))
                                });
                                if joins {
                                    if let Some(have) = open.as_mut() {
                                        have.count += run.count;
                                    }
                                } else {
                                    flush(open.replace(run), &mut self.draw_lists);
                                }
                            }
                            (None, Some(draw)) => {
                                flush(open.take(), &mut self.draw_lists);
                                let push = &queued.push[..queued.push_len as usize];
                                if push.is_empty() {
                                    self.draw_lists[list as usize].push(draw);
                                } else {
                                    self.draw_lists[list as usize].push_with(draw, push);
                                }
                            }
                            (None, None) => {}
                        }
                    }
                    flush(open.take(), &mut self.draw_lists);
                }
                Planned::Lines {
                    list,
                    view,
                    first,
                    count,
                    surface,
                } => {
                    let info = &scratch.views[view as usize];
                    let (viewport, scissor) = scratch.rects[info.rect as usize];
                    let pipeline = match surface {
                        Surface::Scene => &self.fixed.lines_scene,
                        Surface::Output => &self.fixed.lines_output,
                        Surface::Texture => &self.fixed.lines_target,
                    };
                    let push = overlay_push(info, surface, false);
                    let draw = Draw::new(pipeline)
                        .vertex_stream(0, self.streams.lines.buffer(), first * LINE_RECORD_BYTES)
                        .vertices(0, 6)
                        .instances(0, count)
                        .viewport(viewport)
                        .scissor(scissor);
                    stats.draw_calls += 1;
                    self.draw_lists[list as usize].push_with(draw, bytes::of_f32(&push));
                }
                Planned::Billboards {
                    list,
                    run,
                    surface,
                    depth,
                } => {
                    if surface == Surface::Scene {
                        // Built when the queue is flushed, so neighbours
                        // in the sorted order can be merged.
                        scratch.queue.push(QueuedDraw {
                            depth,
                            bias: 0,
                            draw: None,
                            run: Some(run),
                            push: [0; 128],
                            push_len: 0,
                            sequence: 0,
                        });
                        continue;
                    }
                    let info = &scratch.views[run.view as usize];
                    let (viewport, scissor) = scratch.rects[info.rect as usize];
                    let Some(billboard) = frame.billboards.get(run.first_billboard as usize) else {
                        continue;
                    };
                    let Some(group) = billboard_group_in(
                        &self.textures,
                        &self.billboard_groups,
                        billboard.texture.unwrap_or(white),
                        billboard.sampler,
                    ) else {
                        continue;
                    };
                    let pipeline = if surface == Surface::Output {
                        &self.fixed.billboards_output
                    } else {
                        &self.fixed.billboards_target
                    };
                    let push =
                        overlay_push(info, surface, billboard.blend == BillboardBlend::Additive);
                    let draw = Draw::new(pipeline)
                        .bind(0, group)
                        .vertex_stream(
                            0,
                            self.streams.billboards.buffer(),
                            run.first_record * BILLBOARD_RECORD_BYTES,
                        )
                        .vertices(0, 6)
                        .instances(0, run.count)
                        .viewport(viewport)
                        .scissor(scissor);
                    stats.draw_calls += 1;
                    self.draw_lists[list as usize].push_with(draw, bytes::of_f32(&push));
                }
                Planned::Resolve { list, view, target } => {
                    let info = &scratch.views[view as usize];
                    let view = &frame.views[info.index as usize];
                    let (scene, pipeline) = match target {
                        TargetRef::Output => {
                            (self.output_scene.as_ref(), &self.fixed.resolve_output)
                        }
                        TargetRef::Texture(slot) => (
                            self.targets.slot(slot as usize).map(|target| &target.scene),
                            &self.fixed.resolve_target,
                        ),
                    };
                    let Some(scene) = scene else { continue };
                    let push = [
                        info.exposure,
                        Self::tonemap_code(view.tonemap),
                        if info.encode { 1.0 } else { 0.0 },
                        // A render target keeps the scene's coverage as alpha.
                        if target == TargetRef::Output {
                            0.0
                        } else {
                            1.0
                        },
                        0.0,
                        0.0,
                        1.0,
                        1.0,
                    ];
                    let draw = Draw::new(pipeline)
                        .bind(0, &scene.resolve_group)
                        .vertices(0, 3);
                    stats.draw_calls += 1;
                    self.draw_lists[list as usize].push_with(draw, bytes::of_f32(&push));
                }
            }
        }
        Ok(())
    }

    /// Step four: compose the passes and hand the frame to the target.
    #[expect(
        clippy::too_many_lines,
        reason = "one step of the frame, kept in the order it runs"
    )]
    fn submit<T>(
        &mut self,
        extensions: &[&mut dyn RenderExtension],
        stats: &mut FrameStats,
        submit: impl FnOnce(&renew_rhi::Frame<'_>) -> Result<(T, bool), TargetError>,
    ) -> Result<(T, bool), RenderError> {
        let mut passes: Vec<FramePass<'_>> =
            recycle(core::mem::take(&mut self.scratch.frame_passes));
        let mut writes: Vec<BufferWrite<'_>> =
            recycle(core::mem::take(&mut self.scratch.frame_writes));
        let black = Color::new(0.0, 0.0, 0.0, 0.0);
        let scene_of = |target: TargetRef| -> Option<(&SceneImages, Target)> {
            match target {
                TargetRef::Output => self
                    .output_scene
                    .as_ref()
                    .map(|scene| (scene, Target::Surface)),
                TargetRef::Texture(slot) => self
                    .targets
                    .slot(slot as usize)
                    .map(|target| (&target.scene, Target::image(&target.output))),
            }
        };
        for pass in &self.scratch.passes {
            match *pass {
                PassPlan::LocalShadows { list } => passes.push(
                    FramePass::new(&[])
                        .depth(DepthTarget::clear(&self.local_shadow_map, 0.0))
                        .draws(&self.draw_lists[list as usize]),
                ),
                PassPlan::SunShadows { list } => passes.push(
                    FramePass::new(&[])
                        .depth(DepthTarget::clear(&self.sun_shadow_map, 0.0))
                        .draws(&self.draw_lists[list as usize]),
                ),
                PassPlan::Prepass {
                    list,
                    target,
                    clear_depth,
                    clear_normals,
                } => {
                    let Some((scene, _)) = scene_of(target) else {
                        continue;
                    };
                    let color = if clear_normals {
                        ColorTarget::clear(
                            Target::image(&scene.normals),
                            Color::new(0.5, 0.5, 1.0, 0.0),
                        )
                    } else {
                        ColorTarget::load(Target::image(&scene.normals))
                    };
                    let depth = if clear_depth {
                        DepthTarget::clear(&scene.depth, 0.0)
                    } else {
                        DepthTarget::load(&scene.depth)
                    };
                    passes.push(
                        FramePass::new(&[color])
                            .depth(depth)
                            .draws(&self.draw_lists[list as usize]),
                    );
                }
                PassPlan::Scene {
                    list,
                    target,
                    clear,
                    load_depth,
                } => {
                    let Some((scene, _)) = scene_of(target) else {
                        continue;
                    };
                    let color = if clear {
                        ColorTarget::clear(Target::image(&scene.color), black)
                    } else {
                        ColorTarget::load(Target::image(&scene.color))
                    };
                    let depth = if load_depth {
                        DepthTarget::load(&scene.depth)
                    } else {
                        DepthTarget::clear(&scene.depth, 0.0)
                    };
                    passes.push(
                        FramePass::new(&[color])
                            .depth(depth)
                            .draws(&self.draw_lists[list as usize]),
                    );
                }
                PassPlan::Transparent { list, target } => {
                    if self.draw_lists[list as usize].is_empty() {
                        continue;
                    }
                    let Some((scene, _)) = scene_of(target) else {
                        continue;
                    };
                    passes.push(
                        FramePass::new(&[ColorTarget::load(Target::image(&scene.color))])
                            .depth(DepthTarget::read_only(&scene.depth))
                            .draws(&self.draw_lists[list as usize]),
                    );
                }
                PassPlan::Resolve { list, target } => {
                    let Some((_, output)) = scene_of(target) else {
                        continue;
                    };
                    passes.push(
                        FramePass::new(&[ColorTarget::clear(
                            output,
                            Color::new(0.0, 0.0, 0.0, 1.0),
                        )])
                        .draws(&self.draw_lists[list as usize]),
                    );
                }
                PassPlan::Post => {
                    let Some(stack) = self.post.as_ref() else {
                        continue;
                    };
                    let chain = stack.passes(&Target::Surface);
                    for pass in chain.as_slice() {
                        passes.push(pass.clone());
                    }
                    writes.push(stack.buffer_write());
                }
                PassPlan::ClearShadowMaps => {
                    passes.push(
                        FramePass::new(&[]).depth(DepthTarget::clear(&self.local_shadow_map, 0.0)),
                    );
                    passes.push(
                        FramePass::new(&[]).depth(DepthTarget::clear(&self.sun_shadow_map, 0.0)),
                    );
                }
                PassPlan::ClearOutput => {
                    passes.push(FramePass::new(&[ColorTarget::clear(
                        Target::Surface,
                        Color::new(0.0, 0.0, 0.0, 1.0),
                    )]));
                }
                PassPlan::ClearTarget { slot } => {
                    let Some(target) = self.targets.slot(slot as usize) else {
                        continue;
                    };
                    passes.push(FramePass::new(&[ColorTarget::clear(
                        Target::image(&target.output),
                        Color::new(0.0, 0.0, 0.0, 1.0),
                    )]));
                }
                PassPlan::Overlay { list, target } => {
                    if self.draw_lists[list as usize].is_empty() {
                        continue;
                    }
                    let Some((_, output)) = scene_of(target) else {
                        continue;
                    };
                    passes.push(
                        FramePass::new(&[ColorTarget::load(output)])
                            .draws(&self.draw_lists[list as usize]),
                    );
                }
            }
        }
        let streams = &self.streams;
        for stream in [
            &streams.passes,
            &streams.instances,
            &streams.draw_indices,
            &streams.joints,
            &streams.globals,
            &streams.lights,
            &streams.cells,
            &streams.indices,
            &streams.shadow_views,
            &streams.lines,
            &streams.billboards,
            &streams.materials,
        ] {
            if !stream.is_empty() {
                stats.bytes_uploaded += stream.len() as u64;
                writes.push(stream.write());
            }
        }
        // Whole overlay lists handed over by extensions: one pass each.
        for extension in extensions {
            if let Some(list) = extension.overlay_pass()
                && !list.is_empty()
            {
                passes.push(FramePass::new(&[ColorTarget::load(Target::Surface)]).draws(list));
            }
        }
        {
            let mut sink = FrameWrites {
                writes: &mut writes,
            };
            for extension in extensions {
                extension.writes(&mut sink);
            }
        }
        stats.passes = u32::try_from(passes.len()).unwrap_or(u32::MAX);
        let result = submit(&renew_rhi::Frame {
            writes: &writes,
            passes: &passes,
        });
        let frame_passes = recycle(passes);
        let frame_writes = recycle(writes);
        self.scratch.frame_passes = frame_passes;
        self.scratch.frame_writes = frame_writes;
        let (value, recorded) = result?;
        // Only a frame that was really executed has drawn into the images
        // this frame cleared for the first time.
        if recorded {
            self.shadow_maps_ready = true;
            for pass in &self.scratch.passes {
                if let PassPlan::ClearTarget { slot } = *pass
                    && let Some(target) = self.targets.slot(slot as usize)
                    && !self.ready_targets.contains(&(slot, target.generation))
                {
                    self.ready_targets.push((slot, target.generation));
                }
            }
        }
        Ok((value, recorded))
    }

    /// Forgets what a frame that never ran was to leave behind for the
    /// next one: the post chain's history (automatic exposure would read
    /// an image the frame never wrote) and the camera it was drawn from.
    fn forget_frame_history(&mut self) {
        if let Some(stack) = self.post.as_mut() {
            stack.reset_history();
        }
        self.previous_view_projection = None;
    }
}

/// The 128-byte push block of the line and overlay billboard pipelines.
fn overlay_push(info: &ViewInfo, surface: Surface, additive: bool) -> [f32; 32] {
    let mut push = [0.0_f32; 32];
    push[..16].copy_from_slice(&to_array(&info.basis.view_projection));
    #[expect(clippy::cast_precision_loss, reason = "pixel sizes")]
    let (width, height) = (
        info.context.viewport[2] as f32,
        info.context.viewport[3] as f32,
    );
    push[16..20].copy_from_slice(&[width, height, 1.0 / width.max(1.0), 1.0 / height.max(1.0)]);
    let (right, up) = (info.basis.right, info.basis.up);
    push[20..24].copy_from_slice(&[right.x, right.y, right.z, 0.0]);
    push[24..28].copy_from_slice(&[up.x, up.y, up.z, 0.0]);
    let encode = surface == Surface::Output && info.encode;
    push[28..32].copy_from_slice(&[
        1.0,
        if encode { 1.0 } else { 0.0 },
        if additive { 1.0 } else { 0.0 },
        0.0,
    ]);
    push
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Evaluates the polynomial the way `lighting.glsl` does.
    fn ambient_at(coefficients: &[[f32; 3]; 9], n: [f32; 3]) -> [f32; 3] {
        let [x, y, z] = n;
        let terms = [
            1.0,
            y,
            z,
            x,
            x * y,
            y * z,
            3.0 * z * z - 1.0,
            x * z,
            x * x - y * y,
        ];
        let mut out = [0.0; 3];
        for (coefficient, term) in coefficients.iter().zip(terms) {
            for channel in 0..3 {
                out[channel] += coefficient[channel] * term;
            }
        }
        out
    }

    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1.0e-5)
    }

    #[test]
    fn ambient_modes_return_their_colours_along_the_axes() {
        let (sky, equator, ground) = ([0.2, 0.4, 0.9], [0.5, 0.45, 0.4], [0.1, 0.08, 0.05]);
        let hemisphere = ambient_coefficients(&Ambient::Hemisphere { sky, ground });
        assert!(close(ambient_at(&hemisphere, [0.0, 1.0, 0.0]), sky));
        assert!(close(ambient_at(&hemisphere, [0.0, -1.0, 0.0]), ground));
        let trilight = ambient_coefficients(&Ambient::Trilight {
            sky,
            equator,
            ground,
        });
        assert!(close(ambient_at(&trilight, [0.0, 1.0, 0.0]), sky));
        assert!(close(ambient_at(&trilight, [0.0, -1.0, 0.0]), ground));
        assert!(close(ambient_at(&trilight, [1.0, 0.0, 0.0]), equator));
        assert!(close(ambient_at(&trilight, [0.0, 0.0, 1.0]), equator));
        // A constant radiance of one lights a surface with one from every side.
        let mut radiance = [[0.0_f32; 3]; 9];
        radiance[0] = [1.0 / 0.282_095; 3];
        let uniform = ambient_coefficients(&Ambient::SphericalHarmonics(radiance));
        assert!(close(ambient_at(&uniform, [0.6, 0.0, 0.8]), [1.0; 3]));
    }

    #[test]
    fn recycling_keeps_the_allocation() {
        let mut source: Vec<&'static str> = Vec::with_capacity(32);
        source.push("x");
        let pointer = source.as_ptr() as usize;
        let reused: Vec<&str> = recycle(source);
        assert!(reused.is_empty() && reused.capacity() >= 32);
        assert_eq!(reused.as_ptr() as usize, pointer);
    }

    #[test]
    fn billboards_with_hostile_numbers_are_not_sound() {
        assert!(billboard_is_sound(&Billboard::default()));
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(!billboard_is_sound(&Billboard {
                position: Vec3::new(bad, 0.0, 0.0),
                ..Billboard::default()
            }));
            assert!(!billboard_is_sound(&Billboard {
                size: [bad, 1.0],
                ..Billboard::default()
            }));
            assert!(!billboard_is_sound(&Billboard {
                color: [1.0, bad, 1.0, 1.0],
                ..Billboard::default()
            }));
            assert!(!billboard_is_sound(&Billboard {
                rotation: bad,
                ..Billboard::default()
            }));
            assert!(!billboard_is_sound(&Billboard {
                axis: Some(Vec3::new(0.0, bad, 0.0)),
                ..Billboard::default()
            }));
        }
        assert!(!billboard_is_sound(&Billboard {
            size: [0.0, 1.0],
            ..Billboard::default()
        }));
        assert!(!billboard_is_sound(&Billboard {
            size: [-1.0, 1.0],
            ..Billboard::default()
        }));
        assert_eq!(depth_bits(f32::NAN, 10.0), 0);
        assert_eq!(depth_bits(f32::INFINITY, f32::NAN), 16_777_215);
    }

    #[test]
    fn a_dropped_frame_still_owes_its_first_use_clears() {
        with_small_renderer(
            "renew-render-dropped-frame",
            a_dropped_frame_still_owes_its_first_use_clears_on,
        );
    }

    fn a_dropped_frame_still_owes_its_first_use_clears_on(
        device: &renew_rhi::Device,
        target: &mut OffscreenTarget,
        renderer: &mut Renderer,
    ) {
        use crate::frame::{Frame, View};
        use crate::xmath::{look_to, perspective};

        // A render target nothing renders into, shown on a billboard: its
        // image is sampled, so it must have been cleared first.
        let monitor = renderer.create_render_target(8, 8).unwrap();
        let mut frame = Frame::new();
        frame.views.push(View::new(
            look_to(Vec3::new(0.0, 0.0, 5.0), Vec3::new(0.0, 0.0, -1.0), Vec3::Y),
            perspective(0.9, 1.0, 0.1, 100.0),
        ));
        frame.billboards.push(Billboard {
            texture: renderer.render_target_texture(monitor),
            ..Billboard::default()
        });
        let extent = target.extent();
        // The swapchain dropped this frame at acquire: nothing was executed.
        renderer
            .render_with(extent, &frame, &mut [], false, |_| Ok(((), false)))
            .unwrap();
        assert!(!renderer.shadow_maps_ready && renderer.ready_targets.is_empty());
        let owed = renderer.stats.passes;
        // The next frame is drawn, and still carries every first-use clear.
        renderer
            .render_with(extent, &frame, &mut [], false, |composed| {
                target.render_frame(composed).map(|()| ((), true))
            })
            .unwrap();
        assert_eq!(renderer.stats.passes, owed);
        assert!(renderer.shadow_maps_ready && renderer.ready_targets.len() == 1);
        // After a frame that really ran, nothing is left to clear.
        renderer
            .render_with(extent, &frame, &mut [], false, |composed| {
                target.render_frame(composed).map(|()| ((), true))
            })
            .unwrap();
        assert_eq!(
            renderer.stats.passes + 3,
            owed,
            "two shadow maps and one target were cleared once"
        );
        assert_eq!(device.validation_report().errors, 0);
    }

    /// Runs `scenario` on a renderer and a 32 x 32 offscreen target, or
    /// does nothing without a GPU.
    fn with_small_renderer(
        name: &'static str,
        scenario: impl FnOnce(&renew_rhi::Device, &mut OffscreenTarget, &mut Renderer),
    ) {
        if let Some((device, mut target, mut renderer)) = small_renderer(name) {
            scenario(&device, &mut target, &mut renderer);
        }
    }

    /// A renderer and a 32 x 32 offscreen target, or `None` without a GPU.
    #[allow(
        clippy::print_stderr,
        reason = "a machine without a Vulkan runtime skips and says so on the runner's output"
    )]
    fn small_renderer(
        name: &'static str,
    ) -> Option<(renew_rhi::Device, OffscreenTarget, Renderer)> {
        use crate::renderer::RendererDesc;
        use renew_rhi::{Device, DeviceDesc, Validation};
        let Ok(device) = Device::new(&DeviceDesc {
            app_name: name,
            validation: Validation::IfAvailable,
        }) else {
            eprintln!("SKIP: no Vulkan runtime");
            return None;
        };
        let target = device
            .create_offscreen_target(Extent {
                width: 32,
                height: 32,
            })
            .ok()?;
        let renderer = Renderer::new(
            &device,
            &RendererDesc {
                output_format: target.surface_format(),
                shadow_map_size: 64,
                local_shadow_size: 32,
                ..RendererDesc::default()
            },
        )
        .ok()?;
        Some((device, target, renderer))
    }

    #[test]
    #[allow(clippy::too_many_lines, reason = "one scenario, step by step")]
    fn a_material_changed_every_frame_never_waits_on_the_table() {
        with_small_renderer(
            "renew-render-materials",
            a_material_changed_every_frame_never_waits_on_the_table_on,
        );
    }

    #[allow(clippy::too_many_lines, reason = "one scenario, step by step")]
    fn a_material_changed_every_frame_never_waits_on_the_table_on(
        device: &renew_rhi::Device,
        target: &mut OffscreenTarget,
        renderer: &mut Renderer,
    ) {
        use crate::frame::{Frame, View};
        use crate::material::Material;
        use crate::xmath::{look_to, perspective};
        use renew_mesh::MeshData;

        let quad = renderer
            .create_mesh(&MeshData {
                positions: vec![
                    [-1.0, -1.0, 0.0],
                    [1.0, -1.0, 0.0],
                    [1.0, 1.0, 0.0],
                    [-1.0, 1.0, 0.0],
                ],
                indices: vec![0, 1, 2, 0, 2, 3],
                ..MeshData::default()
            })
            .unwrap();
        let flash = renderer
            .create_material(&Material {
                double_sided: true,
                ..Material::unlit([1.0, 0.0, 0.0, 1.0])
            })
            .unwrap();
        let mut frame = Frame::new();
        frame.views.push(View::new(
            look_to(Vec3::new(0.0, 0.0, 3.0), Vec3::new(0.0, 0.0, -1.0), Vec3::Y),
            perspective(0.9, 1.0, 0.1, 100.0),
        ));
        frame.draw(quad, flash, Mat4::IDENTITY);
        // Window semantics: the device may still be busy with earlier frames.
        let mut render = |renderer: &mut Renderer, frame: &Frame| -> [u8; 4] {
            renderer
                .render_with(target.extent(), frame, &mut [], false, |composed| {
                    target.render_frame(composed).map(|()| ((), true))
                })
                .unwrap();
            let mut pixels = vec![0_u8; target.byte_len()];
            target.read_back_into(&mut pixels);
            let at = (16 * 32 + 16) * 4;
            [pixels[at], pixels[at + 1], pixels[at + 2], pixels[at + 3]]
        };
        // Everything created so far settles; past the fold threshold
        // only, so it stays in the frame's stream.
        for _ in 0..10 {
            render(renderer, &frame);
        }
        let writes = renderer.material_table_writes;
        // A hit flash animated every frame: the table is never written,
        // and every frame shows that frame's colour.
        for step in 0..40_u32 {
            let red = if step % 2 == 0 { 0.0 } else { 1.0 };
            renderer
                .set_material(
                    flash,
                    &Material {
                        double_sided: true,
                        ..Material::unlit([red, 0.0, 1.0 - red, 1.0])
                    },
                )
                .unwrap();
            let seen = render(renderer, &frame);
            assert_eq!(
                (seen[0] > 128, seen[2] > 128),
                (red > 0.5, red < 0.5),
                "step {step}: {seen:?}"
            );
            assert!(renderer.stats.bytes_uploaded >= 256);
        }
        assert_eq!(
            renderer.material_table_writes, writes,
            "an animated material is never written into the table"
        );
        // Many materials changed once settle and are folded in with one
        // write; what they show does not change.
        let mut many = Vec::new();
        for _ in 0..FOLD_TEST_MATERIALS {
            many.push(renderer.create_material(&Material::default()).unwrap());
        }
        render(renderer, &frame);
        let writes = renderer.material_table_writes;
        for material in &many {
            renderer
                .set_material(*material, &Material::unlit([0.0, 1.0, 0.0, 1.0]))
                .unwrap();
        }
        frame.draws.clear();
        frame.draw(quad, many[FOLD_TEST_MATERIALS - 1], Mat4::IDENTITY);
        for _ in 0..12 {
            let seen = render(renderer, &frame);
            assert!(seen[1] > 200 && seen[0] < 5, "{seen:?}");
        }
        assert_eq!(
            renderer.material_table_writes,
            writes + 1,
            "settled records are folded in with one write"
        );
        assert_eq!(renderer.material_pending, Vec::<u32>::new());
        // Offscreen, where the device is idle between frames, one settled
        // record is enough to fold.
        renderer
            .set_material(many[0], &Material::unlit([0.0, 0.0, 1.0, 1.0]))
            .unwrap();
        let writes = renderer.material_table_writes;
        for _ in 0..10 {
            renderer.render_offscreen(target, &frame, &mut []).unwrap();
        }
        assert_eq!(renderer.material_table_writes, writes + 1);
        assert_eq!(renderer.material_pending, Vec::<u32>::new());
        assert_eq!(device.validation_report().errors, 0);
    }

    /// Enough materials changed at once for their records to be folded in.
    const FOLD_TEST_MATERIALS: usize = 300;

    #[test]
    fn a_frame_dropped_after_composing_leaves_automatic_exposure_working() {
        with_small_renderer(
            "renew-render-dropped-post",
            a_frame_dropped_after_composing_leaves_automatic_exposure_working_on,
        );
    }

    fn a_frame_dropped_after_composing_leaves_automatic_exposure_working_on(
        device: &renew_rhi::Device,
        target: &mut OffscreenTarget,
        renderer: &mut Renderer,
    ) {
        use crate::frame::{Frame, View};
        use crate::xmath::{look_to, perspective};
        use renew_post::{ExposureMode, PostSettings};
        /// Counts what it is told about frames that never ran.
        struct Listener(u32);
        impl RenderExtension for Listener {
            fn contribute(
                &mut self,
                _: crate::extension::Phase,
                _: &crate::extension::ViewContext,
                _: &mut crate::extension::PhaseItems<'_>,
            ) {
            }
            fn frame_dropped(&mut self) {
                self.0 += 1;
            }
        }

        let mut frame = Frame::new();
        frame.views.push(View::new(
            look_to(Vec3::new(0.0, 0.0, 5.0), Vec3::new(0.0, 0.0, -1.0), Vec3::Y),
            perspective(0.9, 1.0, 0.1, 100.0),
        ));
        let mut post = PostSettings::default();
        post.exposure.mode = ExposureMode::Automatic;
        frame.post = Some(post);
        let extent = target.extent();
        let mut listener = Listener(0);
        // The chain is bound and prepared for the first frame, which the
        // swapchain then drops: the exposure it would have metered was
        // never written.
        renderer
            .render_with(extent, &frame, &mut [&mut listener], false, |_| {
                Ok(((), false))
            })
            .unwrap();
        assert_eq!(listener.0, 1, "extensions hear of the dropped frame");
        for step in 0..4 {
            let outcome = renderer.render_with(extent, &frame, &mut [], false, |composed| {
                target.render_frame(composed).map(|()| ((), true))
            });
            assert!(outcome.is_ok(), "frame {step} after the drop: {outcome:?}");
        }
        // Dropped again in steady state, and still every later frame runs.
        renderer
            .render_with(extent, &frame, &mut [], false, |_| Ok(((), false)))
            .unwrap();
        renderer
            .render_with(extent, &frame, &mut [], false, |composed| {
                target.render_frame(composed).map(|()| ((), true))
            })
            .unwrap();
        assert_eq!(device.validation_report().errors, 0);
    }

    #[cfg(feature = "present")]
    #[test]
    fn a_frame_found_stale_only_at_present_counts_as_run() {
        use renew_rhi::PresentOutcome::{NeedsResize, Presented};
        assert!(window_frame_ran(Presented, 0, 1, 2));
        // Submitted (the slot moved), then presented to a stale swapchain.
        assert!(window_frame_ran(NeedsResize, 0, 1, 2));
        assert!(window_frame_ran(NeedsResize, 1, 0, 2));
        // Dropped at acquire: the slot did not move.
        assert!(!window_frame_ran(NeedsResize, 1, 1, 2));
        // With one frame in flight the slot never moves; a stale outcome
        // is taken as not run.
        assert!(!window_frame_ran(NeedsResize, 0, 0, 1));
    }
}
