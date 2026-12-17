//! The stack: every GPU object of the chain, and the passes of a frame.

use renew_rhi::{
    BindEntry, BindGroupLayout, Buffer, BufferUsage, BufferWrite, Color, ColorTarget,
    ColorTargetState, Device, Draw, DrawList, Extent, Format, FramePass, GraphicsPipeline,
    GraphicsPipelineDesc, Image, ImageDesc, ImageRegion, LayoutEntry, Sampler, SamplerInfo, Stages,
    Target, Wrap,
};

use crate::error::PostError;
use crate::globals::{self, FrameState, GLOBALS_BYTES, PostCamera};
use crate::lut::{self, Lut3d};
use crate::plan::{
    self, ImageClass, MAX_POST_PASSES, PUSH_BYTES, PipelineId, Plan, PlanInputs, Slot, Source,
};
use crate::settings::{ExposureMode, PostSettings};
use crate::shaders;

/// How the stack is built: the formats at each end of the chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct PostDesc {
    /// The format of the final target. Decides the output transform: a
    /// target that encodes sRGB itself, or a floating-point one, is
    /// handed linear display-referred light; any other is handed
    /// sRGB-encoded colour, which is what an 8-bit UNORM surface shows
    /// correctly.
    pub output_format: Format,
    /// The format of the scene-referred images the chain makes for
    /// itself (the full-size passes before tone mapping, bloom, streaks).
    /// Only colour is kept in them, so any renderable format with three
    /// colour channels works, `Rg11b10Float` included; every other image
    /// of the chain has a fixed format of its own. The bound scene colour
    /// may be of any colour format.
    pub scene_format: Format,
}

impl PostDesc {
    /// A chain ending in a target of `output_format`, working in
    /// half-float between.
    #[must_use]
    pub fn new(output_format: Format) -> Self {
        Self {
            output_format,
            scene_format: Format::Rgba16Float,
        }
    }

    /// The same chain with its own scene-referred images in `format`.
    ///
    /// [`PostStack::new`] refuses, with [`PostError::SceneFormat`], a
    /// format without three colour channels (`R16Float`, `Rg16Float`,
    /// `R32Float`, `R8Unorm`, `Rg8Unorm`, depth, block-compressed) or one
    /// the adapter cannot render to. `Rg11b10Float` halves the memory of
    /// the default and gives the same picture. `Rgb10a2Unorm` and the
    /// 8-bit formats are accepted but are not HDR: light above display
    /// white is clipped between passes (bloom and depth of field change).
    #[must_use]
    pub fn scene_format(mut self, format: Format) -> Self {
        self.scene_format = format;
        self
    }
}

/// Whether the chain can keep scene light in images of `format`: three
/// colour channels, renderable. Alpha is never read.
fn holds_scene_light(format: Format) -> bool {
    matches!(
        format,
        Format::Rgba8Unorm
            | Format::Rgba8Srgb
            | Format::Bgra8Unorm
            | Format::Bgra8Srgb
            | Format::Rgba16Float
            | Format::Rgba32Float
            | Format::Rg11b10Float
            | Format::Rgb10a2Unorm
    )
}

/// One quantisation step of a target of `format`, which is how far the
/// last pass dithers: a tenth-bit target needs a quarter of an 8-bit one's
/// noise. Floating-point targets are dithered as for the 8-bit display
/// they are usually shown on.
fn dither_step(format: Format) -> f32 {
    match format {
        Format::Rgb10a2Unorm => 1.0 / 1023.0,
        _ => 1.0 / 255.0,
    }
}

/// Whether a target of `format` is handed linear light rather than
/// sRGB-encoded colour: one that applies the transfer function itself on
/// write, or one that stores light as floating point.
fn wants_linear(format: Format) -> bool {
    format.is_srgb()
        || matches!(
            format,
            Format::R16Float
                | Format::Rg16Float
                | Format::Rgba16Float
                | Format::R32Float
                | Format::Rgba32Float
                | Format::Rg11b10Float
        )
}

/// The space the bound normal image is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NormalSpace {
    /// The camera's view space — the space [`PostCamera::view`] maps the
    /// world into: +Y up, +Z toward the viewer.
    #[default]
    View,
    /// World space; rotated into view space with the camera's view matrix.
    World,
}

/// The scene, as the images the renderer drew it into.
#[derive(Debug, Clone, Copy)]
pub struct PostInputs<'a> {
    /// Scene colour: linear light, any size, any colour format.
    pub color: &'a Image,
    /// Scene depth, reversed (1 near, 0 far, exactly 0 where nothing was
    /// drawn). `None` skips every effect that needs depth.
    pub depth: Option<&'a Image>,
    /// Surface normals as `rgb = normal * 0.5 + 0.5`. `None` rebuilds
    /// them from depth where an effect needs them.
    pub normals: Option<&'a Image>,
    /// The space `normals` is in.
    pub normal_space: NormalSpace,
}

/// The bound scene. The images are shared handles, so the stack keeps
/// them alive for as long as it may draw from them.
struct Bound {
    color: Image,
    depth: Option<Image>,
    normals: Option<Image>,
    normal_space: NormalSpace,
    scene: Extent,
    output: Extent,
}

/// The draws of one planned frame, kept so a frame whose plan has not
/// changed creates nothing.
struct Recorded {
    plan: Plan,
    lists: Vec<DrawList>,
    valid: bool,
}

impl Recorded {
    fn new() -> Self {
        let mut lists = Vec::with_capacity(MAX_POST_PASSES);
        lists.resize_with(MAX_POST_PASSES, DrawList::new);
        Self {
            plan: Plan::empty(),
            lists,
            valid: false,
        }
    }
}

/// The post-processing chain: its pipelines, images and parameters, and
/// the passes it adds to a frame.
///
/// Build one per output target, [`bind`](Self::bind) the scene images,
/// then each frame [`prepare`](Self::prepare), put
/// [`buffer_write`](Self::buffer_write) among the frame's writes and
/// append [`passes`](Self::passes) to its passes. See the crate
/// documentation for the whole flow.
pub struct PostStack {
    desc: PostDesc,
    pipelines: Vec<GraphicsPipeline>,
    /// Indexed by how many images a pass samples, less one.
    layouts: [BindGroupLayout; 4],
    linear: Sampler,
    nearest: Sampler,
    globals_buffer: Buffer,
    globals: [u8; GLOBALS_BYTES],
    white: Image,
    lut: Option<Image>,
    lut_size: u32,
    /// LUT slices per row of the uploaded image.
    lut_per_row: u32,
    dirt: Option<Image>,
    bound: Option<Bound>,
    pool: Vec<Option<Image>>,
    /// One record per exposure parity: a metering chain alternates
    /// between two plans, and each keeps its own draws.
    recorded: [Recorded; 2],
    active: usize,
    prepared: bool,
    time: f32,
    frame_index: u32,
    /// Whether the previous prepared frame metered exposure, which is
    /// what makes its exposure image readable by this one.
    metered_last_frame: bool,
    exposure_parity: u8,
}

impl std::fmt::Debug for PostStack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PostStack")
            .field("desc", &self.desc)
            .field("bound", &self.bound.is_some())
            .field("passes", &self.pass_count())
            .finish_non_exhaustive()
    }
}

impl PostStack {
    /// The most distinct images one frame of the chain can touch, the
    /// three scene inputs included.
    pub const MAX_FRAME_IMAGES: usize = Slot::COUNT + 3;

    /// Build the chain's pipelines and fixed resources.
    ///
    /// # Errors
    ///
    /// [`PostError::SceneFormat`] when `desc.scene_format` cannot hold
    /// scene light (see [`PostDesc::scene_format`]); [`PostError`] when
    /// the device refuses a pipeline, sampler, buffer or image.
    pub fn new(device: &Device, desc: &PostDesc) -> Result<Self, PostError> {
        if !holds_scene_light(desc.scene_format) || !device.supports_format(desc.scene_format, true)
        {
            return Err(PostError::SceneFormat(desc.scene_format));
        }
        let nearest = device.create_sampler_with(&SamplerInfo::nearest())?;
        let linear = device.create_sampler_with(&SamplerInfo::linear().wrap(Wrap::ClampToEdge))?;
        let globals_buffer = device.create_buffer(GLOBALS_BYTES, BufferUsage::PerFrame)?;

        let one = Extent {
            width: 1,
            height: 1,
        };
        let white = device.create_image(&ImageDesc::texture(Format::Rgba8Unorm, one))?;
        white.write(ImageRegion::level(&white, 0, 0), &[255; 4])?;

        let layout = |images: u32| {
            let mut entries = [LayoutEntry::uniform(0, Stages::BOTH); 5];
            for image in 0..images {
                entries[image as usize + 1] = LayoutEntry::sampled(image + 1, Stages::FRAGMENT);
            }
            device.create_bind_group_layout(&entries[..=images as usize])
        };
        let layouts = [layout(1)?, layout(2)?, layout(3)?, layout(4)?];

        let mut pipelines = Vec::with_capacity(PipelineId::COUNT);
        for id in PipelineId::ALL {
            let format = class_format(*desc, id.class());
            let groups = [&layouts[usize::from(id.sampled()) - 1]];
            let targets = [ColorTargetState::opaque(format)];
            #[expect(clippy::cast_possible_truncation, reason = "a small constant")]
            let pipeline_desc =
                GraphicsPipelineDesc::new(shaders::FULLSCREEN_VS, shaders::fragment(id))
                    .bind_groups(&groups)
                    .push_constants(PUSH_BYTES as u32)
                    .color_targets(&targets);
            pipelines.push(device.create_graphics_pipeline(&pipeline_desc)?);
        }

        let mut pool = Vec::with_capacity(Slot::COUNT);
        pool.resize_with(Slot::COUNT, || None);

        Ok(Self {
            desc: *desc,
            pipelines,
            layouts,
            linear,
            nearest,
            globals_buffer,
            globals: [0; GLOBALS_BYTES],
            white,
            lut: None,
            lut_size: 0,
            lut_per_row: 1,
            dirt: None,
            bound: None,
            pool,
            recorded: [Recorded::new(), Recorded::new()],
            active: 0,
            prepared: false,
            time: 0.0,
            frame_index: 0,
            metered_last_frame: false,
            exposure_parity: 0,
        })
    }

    /// The formats this stack was built for.
    #[must_use]
    pub fn desc(&self) -> &PostDesc {
        &self.desc
    }

    /// Forget the recorded draws. They hold the bind groups, and through
    /// them the images, of the plan they were built for; clearing them
    /// is what lets a resize actually free the old images.
    fn invalidate(&mut self) {
        for record in &mut self.recorded {
            record.valid = false;
            for list in &mut record.lists {
                list.clear();
            }
        }
        self.prepared = false;
    }

    /// Bind the scene images the chain reads and the size of the picture
    /// it writes.
    ///
    /// Call at start-up and whenever the scene images are re-created or
    /// the output is resized; binding every frame (images that alternate)
    /// is allowed. The chain's own images are dropped when a size changed
    /// and re-made on demand at the new one, and exposure history is
    /// forgotten then; at unchanged sizes both are kept, and only the
    /// frame's bind groups are rebuilt on the next
    /// [`prepare`](Self::prepare) (the inputs may be other images).
    ///
    /// # Errors
    ///
    /// [`PostError::WrongInputKind`] for a depth image where colour is
    /// expected or the reverse, and [`PostError::EmptyOutput`] for a
    /// zero-sized output or scene.
    pub fn bind(
        &mut self,
        inputs: &PostInputs<'_>,
        output_extent: Extent,
    ) -> Result<(), PostError> {
        if inputs.color.format().is_depth() {
            return Err(PostError::WrongInputKind("colour"));
        }
        if inputs.depth.is_some_and(|image| !image.format().is_depth()) {
            return Err(PostError::WrongInputKind("depth"));
        }
        if inputs
            .normals
            .is_some_and(|image| image.format().is_depth())
        {
            return Err(PostError::WrongInputKind("normal"));
        }
        let scene = inputs.color.extent();
        if output_extent.width == 0
            || output_extent.height == 0
            || scene.width == 0
            || scene.height == 0
        {
            return Err(PostError::EmptyOutput);
        }

        let resized = self
            .bound
            .as_ref()
            .is_none_or(|bound| bound.scene != scene || bound.output != output_extent);
        if resized {
            for slot in &mut self.pool {
                *slot = None;
            }
            self.metered_last_frame = false;
        }
        self.bound = Some(Bound {
            color: inputs.color.clone(),
            depth: inputs.depth.cloned(),
            normals: inputs.normals.cloned(),
            normal_space: inputs.normal_space,
            scene,
            output: output_extent,
        });
        // The draws name the old inputs; the history survives, since
        // `invalidate` leaves it alone.
        let history = self.metered_last_frame;
        self.invalidate();
        self.metered_last_frame = history;
        Ok(())
    }

    /// Set or clear the authored colour-grading LUT.
    ///
    /// How it is indexed and blended is in
    /// [`Tonemap`](crate::Tonemap). Uploads an image; call when the look
    /// changes, not every frame.
    ///
    /// # Errors
    ///
    /// Device refusals creating or filling the image.
    pub fn set_lut(&mut self, device: &Device, lut: Option<&Lut3d>) -> Result<(), PostError> {
        self.invalidate();
        let Some(lut) = lut else {
            self.lut = None;
            self.lut_size = 0;
            self.lut_per_row = 1;
            return Ok(());
        };
        let size = lut.size();
        // As many slices to a row as the adapter's widest image holds.
        let (per_row, rows) = lut::slice_layout(size, device.limits().max_image_dimension);
        let extent = Extent {
            width: per_row * size,
            height: rows * size,
        };
        // Half float keeps the LUT's precision and any output above
        // one; an adapter without it gets the 8-bit strip.
        let (format, strip) = if device.supports_format(Format::Rgba16Float, false) {
            (Format::Rgba16Float, lut.strip_rgba16f(per_row))
        } else {
            (Format::Rgba8Unorm, lut.strip_rgba8(per_row))
        };
        let image = device.create_image(&ImageDesc::texture(format, extent))?;
        image.write(ImageRegion::level(&image, 0, 0), &strip)?;
        self.lut = Some(image);
        self.lut_size = size;
        self.lut_per_row = per_row;
        Ok(())
    }

    /// Set or clear the lens-dirt mask bloom shines through: an image
    /// stretched over the picture, bright where the lens is dirty.
    pub fn set_dirt_mask(&mut self, mask: Option<&Image>) {
        self.invalidate();
        self.dirt = mask.cloned();
    }

    /// Forget what earlier frames left behind: automatic exposure snaps
    /// to the next frame instead of adapting toward it. Call across a
    /// camera cut or a teleport.
    pub fn reset_history(&mut self) {
        self.metered_last_frame = false;
    }

    /// Decide this frame's passes and write its parameters.
    ///
    /// Call once per frame after [`bind`](Self::bind), then render the
    /// frame — every prepared frame must be rendered, because the next
    /// one may read what it wrote. `dt` is the frame's duration in
    /// seconds and drives exposure adaptation and animated noise.
    ///
    /// A frame whose set of enabled effects differs from the last creates
    /// the images and bind groups the new set needs; a frame whose set is
    /// unchanged allocates nothing and makes no GPU call.
    ///
    /// # Errors
    ///
    /// [`PostError::NotBound`] before a scene is bound; device refusals
    /// creating what an effect needs for the first time.
    pub fn prepare(
        &mut self,
        device: &Device,
        settings: &PostSettings,
        camera: &PostCamera,
        dt: f32,
    ) -> Result<(), PostError> {
        let Some(bound) = self.bound.as_ref() else {
            return Err(PostError::NotBound);
        };
        let scene = bound.scene;
        let output = bound.output;
        let has_normals = bound.normals.is_some();
        let normal_mode = match (has_normals, bound.normal_space) {
            (false, _) => 0.0,
            (true, NormalSpace::View) => 1.0,
            (true, NormalSpace::World) => 2.0,
        };
        let metering = settings.exposure.mode == ExposureMode::Automatic;
        let history_valid = metering && self.metered_last_frame;

        let plan = plan::build(
            settings,
            &PlanInputs {
                scene,
                output,
                has_depth: bound.depth.is_some(),
                has_normals,
                has_lut: self.lut.is_some(),
                has_dirt: self.dirt.is_some(),
                has_previous_view: camera.previous_view_projection.is_some(),
                history_valid,
                exposure_parity: self.exposure_parity,
            },
        );

        // Until this frame's draws are known to be whole, there is no
        // prepared frame: a failure below must not leave the passes of an
        // older plan paired with half of a new one.
        self.prepared = false;
        let active = usize::from(self.exposure_parity & 1);
        if !self.recorded[active].valid || self.recorded[active].plan != plan {
            self.record(device, active, &plan, scene, output)?;
        }
        self.active = active;
        self.prepared = true;

        let dt = if dt.is_finite() { dt.max(0.0) } else { 0.0 };
        globals::write(
            &mut self.globals,
            settings,
            camera,
            &FrameState {
                output,
                scene,
                time: self.time,
                frame_index: self.frame_index,
                dt,
                normal_mode,
                lut_size: self.lut_size,
                lut_per_row: self.lut_per_row,
                dither_step: dither_step(self.desc.output_format),
                has_dirt: self.dirt.is_some(),
                history_valid,
                target_encodes: wants_linear(self.desc.output_format),
            },
            None,
        );

        self.time = (self.time + dt) % 3600.0;
        self.frame_index = self.frame_index.wrapping_add(1);
        self.metered_last_frame = metering;
        if metering {
            self.exposure_parity ^= 1;
        }
        Ok(())
    }

    /// Create `slot`'s image if this is the first frame to need it.
    fn ensure(
        &mut self,
        device: &Device,
        slot: Slot,
        scene: Extent,
        output: Extent,
    ) -> Result<(), PostError> {
        let format = class_format(self.desc, slot.class());
        if let Some(entry) = self.pool.get_mut(slot.index())
            && entry.is_none()
        {
            *entry = Some(device.create_image(&ImageDesc::render_target(
                format,
                slot.extent(scene, output),
            ))?);
        }
        Ok(())
    }

    /// Build the draws of `plan` into record `index`: one bind group and
    /// one draw per pass.
    fn record(
        &mut self,
        device: &Device,
        index: usize,
        plan: &Plan,
        scene: Extent,
        output: Extent,
    ) -> Result<(), PostError> {
        // This record's old draws go first: they hold the images of the
        // plan they were made for.
        for list in &mut self.recorded[index].lists {
            list.clear();
        }
        self.recorded[index].valid = false;
        self.release_unused(index, plan);
        for step in plan.steps() {
            if let Some(slot) = step.target {
                self.ensure(device, slot, scene, output)?;
            }
        }
        let Some(bound) = self.bound.as_ref() else {
            return Err(PostError::NotBound);
        };
        // Taken out so the lists can be filled while the rest of the
        // stack is read; put back whatever happens.
        let mut lists = std::mem::take(&mut self.recorded[index].lists);
        let mut outcome = Ok(());
        for (step, list) in plan.steps().iter().zip(lists.iter_mut()) {
            let mut entries = [BindEntry::uniform(0, &self.globals_buffer, 0, GLOBALS_BYTES); 5];
            let mut named = 1;
            for (binding, source) in (1_u32..).zip(step.sources()) {
                let (image, sampler) = self.image(bound, *source);
                entries[named] = BindEntry::image(binding, image, sampler);
                named += 1;
            }
            let layout = &self.layouts[usize::from(step.pipeline.sampled()) - 1];
            let group = match device.create_bind_group(layout, &entries[..named]) {
                Ok(group) => group,
                Err(error) => {
                    outcome = Err(PostError::from(error));
                    break;
                }
            };
            let mut push = [0_u8; PUSH_BYTES];
            for (chunk, value) in push.as_chunks_mut::<4>().0.iter_mut().zip(step.push) {
                *chunk = value.to_le_bytes();
            }
            let pipeline = &self.pipelines[step.pipeline.index()];
            list.push_with(Draw::new(pipeline).bind(0, &group).vertices(0, 3), &push);
        }
        let record = &mut self.recorded[index];
        record.lists = lists;
        record.valid = outcome.is_ok();
        record.plan = *plan;
        outcome
    }

    /// Drop the chain's images that neither `plan` (about to be recorded
    /// into `index`) nor the other, still valid, record uses: an effect
    /// switched off gives its memory back. Exposure history stays while
    /// the plan meters.
    ///
    /// The other record is only kept while `plan` meters: only then does
    /// the parity alternate and the next frame draw from it. A plan that
    /// does not meter stays on this record, so the other one (whatever
    /// the earlier, metering plan used) is forgotten here; otherwise its
    /// draws would hold every image of that plan until the next resize.
    fn release_unused(&mut self, index: usize, plan: &Plan) {
        // A metering plan reads last frame's exposure image even on a
        // frame that snaps; keep both while it meters.
        let meters = plan
            .steps()
            .iter()
            .any(|step| step.pipeline == PipelineId::Exposure);
        if !meters && let Some(other) = self.recorded.get_mut(index ^ 1) {
            other.valid = false;
            for list in &mut other.lists {
                list.clear();
            }
        }
        let mut used = [false; Slot::COUNT];
        let mut mark = |plan: &Plan| {
            for step in plan.steps() {
                let read = step.sources().iter().filter_map(|source| match source {
                    Source::Linear(slot) | Source::Nearest(slot) => Some(*slot),
                    _ => None,
                });
                for slot in step.target.into_iter().chain(read) {
                    if let Some(flag) = used.get_mut(slot.index()) {
                        *flag = true;
                    }
                }
            }
        };
        mark(plan);
        let other = &self.recorded[index ^ 1];
        if other.valid {
            mark(&other.plan);
        }
        for (slot, image) in self.pool.iter_mut().enumerate() {
            let exposure = slot == Slot::Exposure(0).index() || slot == Slot::Exposure(1).index();
            if !(used.get(slot).copied().unwrap_or(true) || meters && exposure) {
                *image = None;
            }
        }
    }

    /// The image and sampler behind `source`. A source nothing is bound
    /// for reads the white texel.
    fn image<'a>(&'a self, bound: &'a Bound, source: Source) -> (&'a Image, &'a Sampler) {
        let pooled = |slot: Slot| self.pool.get(slot.index()).and_then(Option::as_ref);
        let (image, sampler) = match source {
            Source::Color => (Some(&bound.color), &self.linear),
            // Depth is never filtered: blending two depths invents a
            // surface that is not there.
            Source::Depth => (bound.depth.as_ref(), &self.nearest),
            Source::Normals => (bound.normals.as_ref(), &self.linear),
            Source::White => (None, &self.nearest),
            Source::Lut => (self.lut.as_ref(), &self.linear),
            Source::Dirt => (self.dirt.as_ref(), &self.linear),
            Source::Linear(slot) => (pooled(slot), &self.linear),
            Source::Nearest(slot) => (pooled(slot), &self.nearest),
        };
        (image.unwrap_or(&self.white), sampler)
    }

    fn plan(&self) -> &Plan {
        &self.recorded[self.active].plan
    }

    /// How many passes the prepared frame adds; zero before the first
    /// successful [`prepare`](Self::prepare).
    #[must_use]
    pub fn pass_count(&self) -> usize {
        if self.prepared {
            self.plan().steps().len()
        } else {
            0
        }
    }

    /// How many distinct images the prepared frame touches, the bound
    /// scene inputs it reads included.
    #[must_use]
    pub fn frame_image_count(&self) -> usize {
        if !self.prepared {
            return 0;
        }
        let mut seen = [false; Slot::COUNT];
        let mut inputs = [false; 3];
        for step in self.plan().steps() {
            if let Some(slot) = step.target
                && let Some(mark) = seen.get_mut(slot.index())
            {
                *mark = true;
            }
            for source in step.sources() {
                match source {
                    Source::Color => inputs[0] = true,
                    Source::Depth => inputs[1] = true,
                    Source::Normals => inputs[2] = true,
                    Source::Linear(slot) | Source::Nearest(slot) => {
                        if let Some(mark) = seen.get_mut(slot.index()) {
                            *mark = true;
                        }
                    }
                    Source::White | Source::Lut | Source::Dirt => {}
                }
            }
        }
        seen.iter().filter(|used| **used).count() + inputs.iter().filter(|used| **used).count()
    }

    /// Texel bytes of the chain's own intermediate images the stack holds
    /// now (driver padding not counted; the bound inputs, the LUT and the
    /// dirt mask are not the chain's). An effect switched off gives its
    /// images back on the next [`prepare`](Self::prepare); a resize drops
    /// them all.
    #[must_use]
    pub fn held_image_bytes(&self) -> usize {
        self.pool
            .iter()
            .flatten()
            .map(|image| {
                let extent = image.extent();
                image.format().level_bytes(extent.width, extent.height, 1)
            })
            .sum()
    }

    /// This frame's parameter bytes for the chain's uniform buffer. Goes
    /// into the frame's `writes` every frame the passes are rendered: a
    /// per-frame buffer keeps nothing from the frame before.
    #[must_use]
    pub fn buffer_write(&self) -> BufferWrite<'_> {
        BufferWrite::new(&self.globals_buffer, 0, &self.globals)
    }

    /// The prepared frame's passes, in order, the last one rendering
    /// into `output`.
    ///
    /// Every pass draws one triangle over its whole target, so the last
    /// pass overwrites `output` completely. Empty until
    /// [`prepare`](Self::prepare) has succeeded.
    #[must_use]
    pub fn passes(&self, output: &Target) -> PostPasses<'_> {
        let mut passes = PostPasses {
            passes: std::array::from_fn(|_| FramePass::new(&[])),
            len: 0,
        };
        if !self.prepared {
            return passes;
        }
        let record = &self.recorded[self.active];
        let black = Color::new(0.0, 0.0, 0.0, 1.0);
        for (step, list) in record.plan.steps().iter().zip(&record.lists) {
            let target = match step.target {
                Some(slot) => {
                    let Some(image) = self.pool.get(slot.index()).and_then(Option::as_ref) else {
                        continue;
                    };
                    Target::image(image)
                }
                None => output.clone(),
            };
            passes.passes[passes.len] =
                FramePass::new(&[ColorTarget::clear(target, black)]).draws(list);
            passes.len += 1;
        }
        passes
    }
}

/// A frame's post passes, ready to append to a frame's pass list.
#[derive(Clone)]
pub struct PostPasses<'a> {
    passes: [FramePass<'a>; MAX_POST_PASSES],
    len: usize,
}

impl std::fmt::Debug for PostPasses<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PostPasses")
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

impl<'a> PostPasses<'a> {
    /// The passes, in the order they must be recorded.
    #[must_use]
    pub fn as_slice(&self) -> &[FramePass<'a>] {
        &self.passes[..self.len]
    }

    /// How many passes there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// The format of an image of `class` in a chain built from `desc`.
fn class_format(desc: PostDesc, class: ImageClass) -> Format {
    match class {
        ImageClass::Scene => desc.scene_format,
        ImageClass::Display | ImageClass::Blur => Format::Rgba16Float,
        ImageClass::Luma => Format::Rgba8Unorm,
        ImageClass::Exposure => Format::R32Float,
        ImageClass::Occlusion => Format::Rg16Float,
        ImageClass::Output => desc.output_format,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ten_bit_target_is_dithered_by_its_own_finer_step() {
        // Four times the levels, a quarter of the noise: dithering a
        // 10-bit target by an 8-bit step would be visible grain.
        let eight = dither_step(Format::Rgba8Unorm);
        let ten = dither_step(Format::Rgb10a2Unorm);
        assert!((eight * 255.0 - 1.0).abs() < 1e-6);
        assert!((ten * 1023.0 - 1.0).abs() < 1e-6);
        // Floating point is shown on an 8-bit display, and dithered so.
        assert_eq!(dither_step(Format::Rgba16Float), eight);
    }
}
