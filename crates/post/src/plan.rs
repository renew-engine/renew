//! Which passes a frame runs, in what order, reading and writing what.
//!
//! The plan is decided from the settings alone and names images
//! symbolically, so it is plain data: testable without a device and the
//! same whatever draws it. An effect that is off contributes no step.

use renew_rhi::Extent;

use crate::settings::{DebugView, ExposureMode, FocusMode, PostSettings};

/// The most passes one frame of the chain can hold.
pub const MAX_POST_PASSES: usize = 48;

/// Bytes of per-pass constants: two `vec4`s.
pub(crate) const PUSH_BYTES: usize = 32;

/// The most levels a bloom pyramid has: seven at the 1080-line reference
/// picture, two more for scenes up to four times taller.
pub(crate) const MAX_BLOOM_LEVELS: u32 = 9;

/// The most levels a bloom setting asks for, at the reference height.
pub(crate) const MAX_REQUESTED_BLOOM_LEVELS: u32 = 7;

/// The picture height bloom levels are requested against.
const REFERENCE_HEIGHT: f32 = 1080.0;

/// A pipeline of the chain. `Mid` variants write an intermediate image,
/// `Out` variants the final target (whose format may differ).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PipelineId {
    UberMid,
    UberOut,
    FxaaMid,
    FxaaOut,
    SharpenMid,
    SharpenOut,
    StyliseOut,
    BloomPrefilter,
    BloomDown,
    BloomUp,
    Luma,
    LumaReduce,
    Exposure,
    Ao,
    AoBlur,
    Outline,
    Scene,
    DofPrefilter,
    DofBlur,
    DofPost,
    DofComposite,
    MotionBlur,
    Streak,
}

impl PipelineId {
    pub(crate) const COUNT: usize = 23;

    pub(crate) const ALL: [Self; Self::COUNT] = [
        Self::UberMid,
        Self::UberOut,
        Self::FxaaMid,
        Self::FxaaOut,
        Self::SharpenMid,
        Self::SharpenOut,
        Self::StyliseOut,
        Self::BloomPrefilter,
        Self::BloomDown,
        Self::BloomUp,
        Self::Luma,
        Self::LumaReduce,
        Self::Exposure,
        Self::Ao,
        Self::AoBlur,
        Self::Outline,
        Self::Scene,
        Self::DofPrefilter,
        Self::DofBlur,
        Self::DofPost,
        Self::DofComposite,
        Self::MotionBlur,
        Self::Streak,
    ];

    pub(crate) const fn index(self) -> usize {
        self as usize
    }

    /// How many images the pipeline's fragment stage samples.
    pub(crate) const fn sampled(self) -> u8 {
        match self {
            Self::FxaaMid
            | Self::FxaaOut
            | Self::SharpenMid
            | Self::SharpenOut
            | Self::StyliseOut
            | Self::BloomDown
            | Self::Luma
            | Self::LumaReduce
            | Self::AoBlur
            | Self::DofBlur
            | Self::DofPost => 1,
            Self::BloomPrefilter
            | Self::Exposure
            | Self::Ao
            | Self::DofPrefilter
            | Self::MotionBlur
            | Self::Streak => 2,
            Self::BloomUp | Self::Outline | Self::Scene | Self::DofComposite => 3,
            Self::UberMid | Self::UberOut => 4,
        }
    }

    /// The kind of image the pipeline renders into.
    pub(crate) const fn class(self) -> ImageClass {
        match self {
            Self::UberOut | Self::FxaaOut | Self::SharpenOut | Self::StyliseOut => {
                ImageClass::Output
            }
            Self::UberMid | Self::FxaaMid | Self::SharpenMid => ImageClass::Display,
            Self::Luma | Self::LumaReduce => ImageClass::Luma,
            Self::Exposure => ImageClass::Exposure,
            Self::Ao | Self::AoBlur => ImageClass::Occlusion,
            Self::DofPrefilter | Self::DofBlur | Self::DofPost => ImageClass::Blur,
            Self::BloomPrefilter
            | Self::BloomDown
            | Self::BloomUp
            | Self::Outline
            | Self::Scene
            | Self::DofComposite
            | Self::MotionBlur
            | Self::Streak => ImageClass::Scene,
        }
    }
}

/// What an image of the chain holds, which decides its format. Only
/// [`Scene`](Self::Scene) follows the caller's scene format; every other
/// class carries data the chain needs exactly, so its format is fixed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImageClass {
    /// Scene-referred light (colour only), in the scene format.
    Scene,
    /// Display-referred colour with luma in alpha, between the passes
    /// after tone mapping: half float, so nothing is quantised before the
    /// last pass dithers.
    Display,
    /// Log luminance packed into two 8-bit channels.
    Luma,
    /// The adapted exposure in stops, 32-bit float.
    Exposure,
    /// Occlusion and view distance, two half floats.
    Occlusion,
    /// Depth of field: light and the blur radius in alpha, half float.
    Blur,
    /// The final target, in the output format.
    Output,
}

/// An image the chain owns. Each has one job, so each is created at most
/// once and only when a frame first needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Slot {
    /// Scene-sized, scene format: one of the two images the
    /// scene-referred full-size passes alternate between.
    Scene(u8),
    /// Output-sized display colour: one of the two images the
    /// display-referred passes alternate between.
    Display(u8),
    /// Scene-sized display colour, for the display passes that run before
    /// the picture is resampled to the output's size (render scale).
    Prescale(u8),
    /// Half size: occlusion and view distance, then its two blur passes.
    Ao(u8),
    /// Half size: depth-of-field prefilter, blur, fill.
    Dof(u8),
    /// The bloom pyramid going down; level 0 is half size.
    BloomDown(u8),
    /// The bloom pyramid coming back up; level n matches down level n.
    BloomUp(u8),
    /// Half size, scene format: the two images the streak passes
    /// alternate between.
    Streak(u8),
    /// 64 by 64 log luminance.
    Luma64,
    /// 8 by 8 log luminance.
    Luma8,
    /// 1 by 1 adapted exposure; two of them alternate frame by frame.
    Exposure(u8),
}

impl Slot {
    /// How many images a chain of full-size passes alternates between.
    const PAIR: u8 = 2;
    pub(crate) const SCENE: usize = 2;
    pub(crate) const DISPLAY: usize = 2;
    const PRESCALE: usize = 2;
    const AO: usize = 3;
    const DOF: usize = 3;
    const BLOOM_DOWN: usize = MAX_BLOOM_LEVELS as usize;
    const BLOOM_UP: usize = MAX_BLOOM_LEVELS as usize - 1;
    const STREAK: usize = 2;
    pub(crate) const COUNT: usize = Self::SCENE
        + Self::DISPLAY
        + Self::PRESCALE
        + Self::AO
        + Self::DOF
        + Self::BLOOM_DOWN
        + Self::BLOOM_UP
        + Self::STREAK
        + 2
        + 2;

    pub(crate) const fn index(self) -> usize {
        let scene = 0;
        let display = scene + Self::SCENE;
        let prescale = display + Self::DISPLAY;
        let ao = prescale + Self::PRESCALE;
        let dof = ao + Self::AO;
        let down = dof + Self::DOF;
        let up = down + Self::BLOOM_DOWN;
        let streak = up + Self::BLOOM_UP;
        let luma = streak + Self::STREAK;
        match self {
            Self::Scene(n) => scene + n as usize,
            Self::Display(n) => display + n as usize,
            Self::Prescale(n) => prescale + n as usize,
            Self::Ao(n) => ao + n as usize,
            Self::Dof(n) => dof + n as usize,
            Self::BloomDown(n) => down + n as usize,
            Self::BloomUp(n) => up + n as usize,
            Self::Streak(n) => streak + n as usize,
            Self::Luma64 => luma,
            Self::Luma8 => luma + 1,
            Self::Exposure(n) => luma + 2 + n as usize,
        }
    }

    /// What the image holds, which decides its format.
    pub(crate) const fn class(self) -> ImageClass {
        match self {
            Self::Scene(_) | Self::BloomDown(_) | Self::BloomUp(_) | Self::Streak(_) => {
                ImageClass::Scene
            }
            Self::Display(_) | Self::Prescale(_) => ImageClass::Display,
            Self::Ao(_) => ImageClass::Occlusion,
            Self::Dof(_) => ImageClass::Blur,
            Self::Luma64 | Self::Luma8 => ImageClass::Luma,
            Self::Exposure(_) => ImageClass::Exposure,
        }
    }

    /// The image's size for a scene of `scene` shown at `output`.
    pub(crate) fn extent(self, scene: Extent, output: Extent) -> Extent {
        match self {
            Self::Scene(_) | Self::Prescale(_) => scene,
            Self::Display(_) => output,
            Self::Ao(_) | Self::Dof(_) | Self::Streak(_) => shrink(scene, 1),
            Self::BloomDown(level) | Self::BloomUp(level) => shrink(scene, u32::from(level) + 1),
            Self::Luma64 => square(64),
            Self::Luma8 => square(8),
            Self::Exposure(_) => square(1),
        }
    }
}

fn square(side: u32) -> Extent {
    Extent {
        width: side,
        height: side,
    }
}

/// `extent` halved `times` times, rounding up, never below one pixel.
pub(crate) fn shrink(extent: Extent, times: u32) -> Extent {
    let mut out = extent;
    for _ in 0..times {
        out.width = out.width.div_ceil(2).max(1);
        out.height = out.height.div_ceil(2).max(1);
    }
    out
}

/// What a pass samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    /// The bound scene colour.
    Color,
    /// The bound scene depth.
    Depth,
    /// The bound scene normals.
    Normals,
    /// A 1 by 1 white texture, for a slot nothing fills.
    White,
    /// The authored LUT strip.
    Lut,
    /// The lens-dirt mask.
    Dirt,
    /// One of the chain's own images, filtered.
    Linear(Slot),
    /// One of the chain's own images, unfiltered.
    Nearest(Slot),
}

/// One pass of the chain.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Step {
    pub pipeline: PipelineId,
    pub sources: [Source; 4],
    pub source_count: u8,
    /// The image written; `None` is the frame's output.
    pub target: Option<Slot>,
    /// The pass's two constant vectors.
    pub push: [f32; 8],
}

impl Step {
    fn new(pipeline: PipelineId, sources: &[Source], target: Option<Slot>, push: [f32; 8]) -> Self {
        let mut list = [Source::White; 4];
        for (slot, source) in list.iter_mut().zip(sources) {
            *slot = *source;
        }
        Self {
            pipeline,
            sources: list,
            #[expect(clippy::cast_possible_truncation, reason = "at most four sources")]
            source_count: sources.len().min(4) as u8,
            target,
            push,
        }
    }

    pub(crate) fn sources(&self) -> &[Source] {
        &self.sources[..self.source_count as usize]
    }
}

/// The frame's passes, in order.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Plan {
    steps: [Step; MAX_POST_PASSES],
    len: usize,
}

impl PartialEq for Plan {
    fn eq(&self, other: &Self) -> bool {
        self.steps() == other.steps()
    }
}

impl Plan {
    pub(crate) fn empty() -> Self {
        Self {
            steps: [Step::new(PipelineId::UberOut, &[], None, [0.0; 8]); MAX_POST_PASSES],
            len: 0,
        }
    }

    fn push(&mut self, step: Step) {
        debug_assert!(
            self.len < MAX_POST_PASSES,
            "the chain outgrew MAX_POST_PASSES"
        );
        if let Some(slot) = self.steps.get_mut(self.len) {
            *slot = step;
            self.len += 1;
        }
    }

    pub(crate) fn steps(&self) -> &[Step] {
        &self.steps[..self.len]
    }
}

/// What the plan needs to know beyond the settings.
#[derive(Debug, Clone, Copy)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about what is bound, not states of one machine"
)]
pub(crate) struct PlanInputs {
    pub scene: Extent,
    /// The final target's size.
    pub output: Extent,
    pub has_depth: bool,
    pub has_normals: bool,
    pub has_lut: bool,
    pub has_dirt: bool,
    /// Whether last frame's view-projection was supplied.
    pub has_previous_view: bool,
    /// Whether the exposure image written last frame may be read.
    pub history_valid: bool,
    /// Which of the two exposure images this frame writes.
    pub exposure_parity: u8,
}

/// How many pyramid levels a scene of `scene` gets for a request of
/// `requested` levels at the 1080-line reference picture, and how much
/// of the coarsest one is blended in (`0..=1`).
///
/// One level more for each doubling of the scene's height, one fewer for
/// each halving, so the coarsest level (which sets how far the glow
/// reaches) covers the same share of the picture at any resolution; at
/// least two, and never down to a single pixel. Between doublings the
/// coarsest level fades in with the fraction of the doubling the height
/// has covered, so a height that changes smoothly (dynamic resolution)
/// widens the glow smoothly: one line more never pops a level in.
pub(crate) fn bloom_levels(requested: u32, scene: Extent) -> (u32, f32) {
    let short = scene.width.min(scene.height).max(1);
    // Level n is the scene halved n + 1 times; keep the last at 2 px or more.
    let fit = short.bit_width().saturating_sub(2).max(2);
    #[expect(
        clippy::cast_precision_loss,
        reason = "image heights are far below 2^24"
    )]
    let doublings = (scene.height.max(1) as f32 / REFERENCE_HEIGHT).log2();
    let whole = doublings.ceil();
    // The share of the last doubling covered: 1 on a doubling itself.
    let fraction = (doublings - (whole - 1.0)).clamp(0.0, 1.0);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a small whole number: a u32 height spans at most 32 doublings"
    )]
    let shift = whole as i32;
    let base = requested.clamp(2, MAX_REQUESTED_BLOOM_LEVELS).cast_signed();
    let wanted = base.saturating_add(shift);
    let levels = wanted
        .clamp(2, MAX_BLOOM_LEVELS.cast_signed())
        .cast_unsigned()
        .min(fit);
    // A count held by a limit has no level fading in.
    let fade = if levels.cast_signed() == wanted {
        fraction
    } else {
        1.0
    };
    (levels, fade)
}

fn flag(on: bool) -> f32 {
    if on { 1.0 } else { 0.0 }
}

/// Decide the frame's passes.
#[expect(
    clippy::too_many_lines,
    reason = "one effect after another, in the order the chain applies them"
)]
pub(crate) fn build(settings: &PostSettings, inputs: &PlanInputs) -> Plan {
    let mut plan = Plan::empty();
    // The scene-referred colour so far. Each full-size pass reads it from
    // one of two images and writes the other.
    let mut current = Source::Color;
    let mut scene_slots = 0_u8;
    let mut next_scene = || {
        let slot = Slot::Scene(scene_slots % Slot::PAIR);
        scene_slots += 1;
        slot
    };
    let depth = if inputs.has_depth {
        Source::Depth
    } else {
        Source::White
    };
    // Passes that want normals read depth through the same slot when no
    // normal image is bound, and rebuild them from it.
    let normals = if inputs.has_normals {
        Source::Normals
    } else {
        depth
    };

    let outline = &settings.outline;
    if outline.enabled && inputs.has_depth && outline.opacity > 0.0 {
        let target = next_scene();
        plan.push(Step::new(
            PipelineId::Outline,
            &[current, depth, normals],
            Some(target),
            [0.0; 8],
        ));
        current = Source::Linear(target);
    }

    let ao = &settings.ambient_occlusion;
    let ao_on = ao.enabled && inputs.has_depth && ao.intensity > 0.0;
    if ao_on {
        plan.push(Step::new(
            PipelineId::Ao,
            &[depth, normals],
            Some(Slot::Ao(0)),
            [0.0; 8],
        ));
        // The blur and the upsample read texels exactly; occlusion images
        // are never filtered (view distance travels in them).
        plan.push(Step::new(
            PipelineId::AoBlur,
            &[Source::Nearest(Slot::Ao(0))],
            Some(Slot::Ao(1)),
            [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        ));
        plan.push(Step::new(
            PipelineId::AoBlur,
            &[Source::Nearest(Slot::Ao(1))],
            Some(Slot::Ao(2)),
            [0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        ));
    }

    let fog_on = settings.fog.enabled && inputs.has_depth;
    // The depth and occlusion views are drawn by the composite pass, in
    // place of the scene.
    let view = match settings.debug_view {
        DebugView::Depth if inputs.has_depth => 1.0,
        DebugView::AmbientOcclusion if inputs.has_depth => 2.0,
        _ => 0.0,
    };
    // While one of them is shown, the effects that would blur or glow
    // over it are left out.
    let viewing = view > 0.0;
    if ao_on || fog_on || viewing {
        let target = next_scene();
        let occlusion = if ao_on {
            Source::Nearest(Slot::Ao(2))
        } else {
            Source::White
        };
        plan.push(Step::new(
            PipelineId::Scene,
            &[current, depth, occlusion],
            Some(target),
            [flag(ao_on), view, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        ));
        current = Source::Linear(target);
    }

    let dof = &settings.depth_of_field;
    let tilt_shift = matches!(dof.mode, FocusMode::TiltShift { .. });
    if dof.enabled && !viewing && (inputs.has_depth || tilt_shift) && dof.max_blur > 0.0 {
        let target = next_scene();
        plan.push(Step::new(
            PipelineId::DofPrefilter,
            &[current, depth],
            Some(Slot::Dof(0)),
            [0.0; 8],
        ));
        plan.push(Step::new(
            PipelineId::DofBlur,
            &[Source::Linear(Slot::Dof(0))],
            Some(Slot::Dof(1)),
            [0.0; 8],
        ));
        plan.push(Step::new(
            PipelineId::DofPost,
            &[Source::Linear(Slot::Dof(1))],
            Some(Slot::Dof(2)),
            [0.0; 8],
        ));
        plan.push(Step::new(
            PipelineId::DofComposite,
            &[current, depth, Source::Linear(Slot::Dof(2))],
            Some(target),
            [0.0; 8],
        ));
        current = Source::Linear(target);
    }

    let motion = &settings.motion_blur;
    if motion.enabled
        && !viewing
        && inputs.has_depth
        && inputs.has_previous_view
        && motion.shutter > 0.0
    {
        let target = next_scene();
        plan.push(Step::new(
            PipelineId::MotionBlur,
            &[current, depth],
            Some(target),
            [0.0; 8],
        ));
        current = Source::Linear(target);
    }

    let auto = settings.exposure.mode == ExposureMode::Automatic;
    let exposure_image = Slot::Exposure(inputs.exposure_parity & 1);
    if auto {
        plan.push(Step::new(
            PipelineId::Luma,
            &[current],
            Some(Slot::Luma64),
            [0.0; 8],
        ));
        plan.push(Step::new(
            PipelineId::LumaReduce,
            &[Source::Linear(Slot::Luma64)],
            Some(Slot::Luma8),
            [0.0; 8],
        ));
        // The first metered frame has no history to read: it snaps.
        let previous = if inputs.history_valid {
            Source::Nearest(Slot::Exposure((inputs.exposure_parity ^ 1) & 1))
        } else {
            Source::White
        };
        plan.push(Step::new(
            PipelineId::Exposure,
            &[Source::Linear(Slot::Luma8), previous],
            Some(exposure_image),
            [
                flag(inputs.history_valid),
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
            ],
        ));
    }

    let bloom = &settings.bloom;
    let bloom_on = bloom.enabled
        && !viewing
        && (bloom.intensity > 0.0 || (inputs.has_dirt && bloom.dirt_intensity > 0.0));
    if bloom_on {
        let (levels, coarsest) = bloom_levels(bloom.levels, inputs.scene);
        let metered = if auto {
            Source::Nearest(exposure_image)
        } else {
            Source::White
        };
        plan.push(Step::new(
            PipelineId::BloomPrefilter,
            &[current, metered],
            Some(Slot::BloomDown(0)),
            [flag(auto), 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        ));
        #[expect(clippy::cast_possible_truncation, reason = "levels is at most seven")]
        for level in 1..levels as u8 {
            plan.push(Step::new(
                PipelineId::BloomDown,
                &[Source::Linear(Slot::BloomDown(level - 1))],
                Some(Slot::BloomDown(level)),
                [0.0; 8],
            ));
        }
        #[expect(clippy::cast_possible_truncation, reason = "levels is at most seven")]
        let last = levels as u8 - 1;
        for level in (0..last).rev() {
            let low = if level + 1 == last {
                Source::Linear(Slot::BloomDown(last))
            } else {
                Source::Linear(Slot::BloomUp(level + 1))
            };
            let dirt = if inputs.has_dirt {
                Source::Dirt
            } else {
                Source::White
            };
            // The step that brings in the coarsest level takes only its
            // faded share of it.
            let share = if level + 1 == last { coarsest } else { 1.0 };
            plan.push(Step::new(
                PipelineId::BloomUp,
                &[low, Source::Linear(Slot::BloomDown(level)), dirt],
                Some(Slot::BloomUp(level)),
                [flag(level == 0), share, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            ));
        }
    }

    let streaks = &settings.streaks;
    let streaks_on = streaks.enabled && !viewing && streaks.intensity > 0.0 && streaks.length > 0.0;
    if streaks_on {
        let metered = if auto {
            Source::Nearest(exposure_image)
        } else {
            Source::White
        };
        plan.push(Step::new(
            PipelineId::BloomPrefilter,
            &[current, metered],
            Some(Slot::Streak(0)),
            [flag(auto), 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        ));
        plan.push(Step::new(
            PipelineId::Streak,
            &[Source::Linear(Slot::Streak(0)), Source::White],
            Some(Slot::Streak(1)),
            [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        ));
        plan.push(Step::new(
            PipelineId::Streak,
            &[Source::Linear(Slot::Streak(1)), Source::White],
            Some(Slot::Streak(0)),
            [4.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        ));
        // The last pass lays the streaks over the bloom, so the tone
        // pass still reads one image.
        let under = if bloom_on {
            Source::Linear(Slot::BloomUp(0))
        } else {
            Source::White
        };
        plan.push(Step::new(
            PipelineId::Streak,
            &[Source::Linear(Slot::Streak(0)), under],
            Some(Slot::Streak(1)),
            [16.0, 1.0, flag(bloom_on), 0.0, 0.0, 0.0, 0.0, 0.0],
        ));
    }

    // The display-referred tail: whichever of these is last writes the
    // output and runs the finishing steps. With a render scale, the passes
    // that read the picture filtered (tone, anti-aliasing, sharpening) run
    // at the scene's size up to the last of them, which resamples to the
    // output's size as it reads: edges are found and sharpened on the
    // scene's own pixels, not on an enlarged copy. Stylise always works in
    // output pixels.
    let fxaa_on = settings.fxaa.enabled;
    let sharpen_on = settings.sharpen.enabled && settings.sharpen.strength > 0.0;
    let stylise_on = settings.stylise.enabled;
    let rescaled = inputs.scene != inputs.output;
    let resamplers = 1 + u8::from(fxaa_on) + u8::from(sharpen_on);
    let mut resampled = 0_u8;
    let mut display_slots = 0_u8;
    let mut prescale_slots = 0_u8;
    // The intermediate the next display pass writes.
    let mut next_display = || {
        resampled += 1;
        if rescaled && resampled < resamplers {
            let slot = Slot::Prescale(prescale_slots % Slot::PAIR);
            prescale_slots += 1;
            slot
        } else {
            let slot = Slot::Display(display_slots % Slot::PAIR);
            display_slots += 1;
            slot
        }
    };

    let uber_last = !(fxaa_on || sharpen_on || stylise_on);
    let glow = if streaks_on {
        Source::Linear(Slot::Streak(1))
    } else if bloom_on {
        Source::Linear(Slot::BloomUp(0))
    } else {
        Source::White
    };
    let metered = if auto {
        Source::Nearest(exposure_image)
    } else {
        Source::White
    };
    // What the tone pass shows: the picture, a view the composite pass
    // already drew (passed through untouched), or the glow alone.
    let shown = match settings.debug_view {
        DebugView::Glow => 2.0,
        _ if viewing => 1.0,
        _ => 0.0,
    };
    let lut = if inputs.has_lut {
        Source::Lut
    } else {
        Source::White
    };
    let uber_target = if uber_last {
        None
    } else {
        Some(next_display())
    };
    plan.push(Step::new(
        if uber_last {
            PipelineId::UberOut
        } else {
            PipelineId::UberMid
        },
        &[current, glow, lut, metered],
        uber_target,
        [
            flag(uber_last),
            flag(auto),
            flag(bloom_on || streaks_on),
            shown,
            0.0,
            0.0,
            0.0,
            0.0,
        ],
    ));
    let mut display = uber_target;

    if fxaa_on {
        let last = !(sharpen_on || stylise_on);
        let target = if last { None } else { Some(next_display()) };
        if let Some(source) = display {
            plan.push(Step::new(
                if last {
                    PipelineId::FxaaOut
                } else {
                    PipelineId::FxaaMid
                },
                &[Source::Linear(source)],
                target,
                [flag(last), 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            ));
        }
        display = target;
    }
    if sharpen_on {
        let last = !stylise_on;
        let target = if last { None } else { Some(next_display()) };
        if let Some(source) = display {
            plan.push(Step::new(
                if last {
                    PipelineId::SharpenOut
                } else {
                    PipelineId::SharpenMid
                },
                &[Source::Linear(source)],
                target,
                [flag(last), 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            ));
        }
        display = target;
    }
    if stylise_on && let Some(source) = display {
        plan.push(Step::new(
            PipelineId::StyliseOut,
            &[Source::Linear(source)],
            None,
            [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        ));
    }

    plan
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::PostSettings;

    fn inputs() -> PlanInputs {
        PlanInputs {
            scene: Extent {
                width: 1920,
                height: 1080,
            },
            output: Extent {
                width: 1920,
                height: 1080,
            },
            has_depth: true,
            has_normals: true,
            has_lut: false,
            has_dirt: false,
            has_previous_view: true,
            history_valid: true,
            exposure_parity: 0,
        }
    }

    fn everything() -> PostSettings {
        let mut s = PostSettings::default();
        s.exposure.mode = ExposureMode::Automatic;
        s.bloom.enabled = true;
        s.bloom.levels = 7;
        s.fxaa.enabled = true;
        s.sharpen.enabled = true;
        s.stylise.enabled = true;
        s.ambient_occlusion.enabled = true;
        s.outline.enabled = true;
        s.fog.enabled = true;
        s.depth_of_field.enabled = true;
        s.motion_blur.enabled = true;
        s.streaks.enabled = true;
        s
    }

    #[test]
    fn the_default_chain_is_one_pass_to_the_output() {
        let plan = build(&PostSettings::default(), &inputs());
        assert_eq!(plan.steps().len(), 1);
        assert_eq!(plan.steps()[0].pipeline, PipelineId::UberOut);
        assert_eq!(plan.steps()[0].target, None);
    }

    #[test]
    fn every_plan_ends_at_the_output_and_reads_only_what_was_written() {
        let mut variants = vec![PostSettings::default(), everything()];
        let mut only_fxaa = PostSettings::default();
        only_fxaa.fxaa.enabled = true;
        variants.push(only_fxaa);
        let mut bloom_two = PostSettings::default();
        bloom_two.bloom.enabled = true;
        bloom_two.bloom.levels = 2;
        variants.push(bloom_two);
        let mut fxaa_sharpen = PostSettings::default();
        fxaa_sharpen.fxaa.enabled = true;
        fxaa_sharpen.sharpen.enabled = true;
        variants.push(fxaa_sharpen);

        let half = Extent {
            width: 960,
            height: 540,
        };
        let scales = [
            inputs(),
            PlanInputs {
                scene: half,
                ..inputs()
            },
        ];
        for (settings, inputs) in variants
            .iter()
            .flat_map(|settings| scales.iter().map(move |inputs| (settings, inputs)))
        {
            let plan = build(settings, inputs);
            let steps = plan.steps();
            assert!(steps.len() <= MAX_POST_PASSES);
            let mut written = [false; Slot::COUNT];
            // Last frame's exposure image is legitimately read first.
            written[Slot::Exposure(1).index()] = true;
            for (index, step) in steps.iter().enumerate() {
                assert_eq!(
                    step.source_count,
                    step.pipeline.sampled(),
                    "step {index} ({:?}) names the wrong number of images",
                    step.pipeline
                );
                assert_eq!(
                    step.pipeline.index(),
                    PipelineId::ALL
                        .iter()
                        .position(|id| *id == step.pipeline)
                        .unwrap()
                );
                for source in step.sources() {
                    if let Source::Linear(slot) | Source::Nearest(slot) = source {
                        assert!(
                            written[slot.index()],
                            "step {index} reads {slot:?} unwritten"
                        );
                        assert_ne!(Some(*slot), step.target, "step {index} feeds back");
                    }
                }
                if let Some(slot) = step.target {
                    assert_eq!(
                        slot.class(),
                        step.pipeline.class(),
                        "step {index} ({:?}) writes {slot:?}, an image of another format",
                        step.pipeline
                    );
                    written[slot.index()] = true;
                    assert!(
                        index + 1 < steps.len(),
                        "the last step must write the output"
                    );
                } else {
                    assert_eq!(index + 1, steps.len(), "only the last step is the output");
                    assert_eq!(step.pipeline.class(), ImageClass::Output);
                }
                // Only scene-sized display images are read before the last
                // resampling pass; the output-sized ones only after it.
                if inputs.scene == inputs.output {
                    assert!(!matches!(step.target, Some(Slot::Prescale(_))));
                }
            }
        }
    }

    #[test]
    fn a_debug_view_drops_what_would_blur_it() {
        let mut settings = everything();
        settings.debug_view = DebugView::Depth;
        let plan = build(&settings, &inputs());
        let has = |id: PipelineId| plan.steps().iter().any(|step| step.pipeline == id);
        assert!(has(PipelineId::Scene));
        assert!(!has(PipelineId::DofBlur) && !has(PipelineId::MotionBlur));
        assert!(!has(PipelineId::BloomDown) && !has(PipelineId::Streak));
        // Without depth there is nothing to view: the picture is shown.
        let mut blind = inputs();
        blind.has_depth = false;
        let plan = build(&settings, &blind);
        assert!(
            plan.steps()
                .iter()
                .any(|step| step.pipeline == PipelineId::BloomDown)
        );
    }

    #[test]
    fn the_full_chain_fits() {
        let plan = build(&everything(), &inputs());
        // 1 outline, 3 occlusion, 1 composite, 4 depth of field, 1 motion,
        // 3 exposure, 7 down, 6 up, 4 streak, 4 display.
        assert_eq!(plan.steps().len(), 34);
        // One bloom level (a down and an up pass) more per doubling of
        // the height, and one for a height part of the way to the next
        // doubling (it fades in); nine levels at most.
        for (height, passes) in [
            (540, 32),
            (720, 34),
            (1527, 36),
            (2160, 36),
            (3000, 38),
            (4320, 38),
            (8640, 38),
        ] {
            let mut tall = inputs();
            tall.scene = Extent {
                width: height * 16 / 9,
                height,
            };
            assert_eq!(
                build(&everything(), &tall).steps().len(),
                passes,
                "{height} lines"
            );
            assert!(passes <= MAX_POST_PASSES);
        }
    }

    #[test]
    fn slots_index_densely_and_small_scenes_get_fewer_bloom_levels() {
        let mut seen = [false; Slot::COUNT];
        let all = (0..2)
            .map(Slot::Scene)
            .chain((0..2).map(Slot::Display))
            .chain((0..2).map(Slot::Prescale))
            .chain((0..3).map(Slot::Ao))
            .chain((0..3).map(Slot::Dof))
            .chain((0..9).map(Slot::BloomDown))
            .chain((0..8).map(Slot::BloomUp))
            .chain((0..2).map(Slot::Streak))
            .chain([
                Slot::Luma64,
                Slot::Luma8,
                Slot::Exposure(0),
                Slot::Exposure(1),
            ]);
        for slot in all {
            assert!(!seen[slot.index()], "{slot:?} collides");
            seen[slot.index()] = true;
        }
        assert!(seen.iter().all(|s| *s));

        let tiny = Extent {
            width: 64,
            height: 48,
        };
        assert_eq!(bloom_levels(7, tiny).0, 3);
        assert_eq!(bloom_levels(7, inputs().scene), (7, 1.0));
        assert_eq!(bloom_levels(0, inputs().scene), (2, 1.0));
        assert_eq!(bloom_levels(u32::MAX, inputs().scene), (7, 1.0));
    }

    #[test]
    fn bloom_reaches_the_same_share_of_the_picture_at_any_resolution() {
        // A texel of the coarsest level spans 2^levels scene pixels; as a
        // share of the picture's height (how far the glow reaches) it must
        // not follow the pixel count.
        let share = |height: u32| {
            let scene = Extent {
                width: height * 16 / 9,
                height,
            };
            let (levels, fade) = bloom_levels(6, scene);
            (f64::from(levels - 1) + f64::from(fade)).exp2() / f64::from(height)
        };
        let reference = share(1080);
        for height in [540, 720, 1527, 1528, 2160, 3000, 4320] {
            let ratio = share(height) / reference;
            assert!(
                (0.99..1.01).contains(&ratio),
                "{height} lines: glow share {ratio} of the reference"
            );
        }
    }

    #[test]
    fn bloom_widens_smoothly_as_the_scene_height_changes() {
        // Dynamic resolution moves the height a line at a time: the
        // coarsest level fades in, so the effective depth of the pyramid
        // (levels less one, plus the faded share) never jumps.
        let depth = |height: u32| {
            let (levels, fade) = bloom_levels(
                6,
                Extent {
                    width: height * 16 / 9,
                    height,
                },
            );
            f64::from(levels - 1) + f64::from(fade)
        };
        let mut last = depth(600);
        for height in 601..=3000 {
            let now = depth(height);
            assert!(
                (now - last).abs() < 0.01,
                "{height} lines: depth {last} -> {now}"
            );
            last = now;
        }
    }

    #[test]
    fn a_render_scale_runs_anti_aliasing_on_scene_pixels() {
        let mut settings = PostSettings::default();
        settings.fxaa.enabled = true;
        settings.sharpen.enabled = true;
        let scaled = PlanInputs {
            scene: Extent {
                width: 1280,
                height: 720,
            },
            ..inputs()
        };
        let plan = build(&settings, &scaled);
        let targets: Vec<_> = plan.steps().iter().map(|step| step.target).collect();
        // Tone and FXAA at the scene's size; sharpen resamples to the output.
        assert_eq!(
            targets,
            [Some(Slot::Prescale(0)), Some(Slot::Prescale(1)), None]
        );
        let native = build(&settings, &inputs());
        assert!(
            native
                .steps()
                .iter()
                .all(|step| !matches!(step.target, Some(Slot::Prescale(_))))
        );
    }
}
