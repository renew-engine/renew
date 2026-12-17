//! The chain's compiled shaders. Sources and the command that built each
//! blob are in `shaders/`.

use crate::plan::PipelineId;

/// The one vertex stage: a triangle covering the target.
pub(crate) static FULLSCREEN_VS: &[u8] = include_bytes!("../shaders/fullscreen.vert.spv");

static UBER: &[u8] = include_bytes!("../shaders/uber.frag.spv");
static FXAA: &[u8] = include_bytes!("../shaders/fxaa.frag.spv");
static SHARPEN: &[u8] = include_bytes!("../shaders/sharpen.frag.spv");
static STYLISE: &[u8] = include_bytes!("../shaders/stylise.frag.spv");
static BLOOM_PREFILTER: &[u8] = include_bytes!("../shaders/bloom_prefilter.frag.spv");
static BLOOM_DOWN: &[u8] = include_bytes!("../shaders/bloom_down.frag.spv");
static BLOOM_UP: &[u8] = include_bytes!("../shaders/bloom_up.frag.spv");
static LUMA: &[u8] = include_bytes!("../shaders/luma.frag.spv");
static LUMA_REDUCE: &[u8] = include_bytes!("../shaders/luma_reduce.frag.spv");
static EXPOSURE: &[u8] = include_bytes!("../shaders/exposure.frag.spv");
static AO: &[u8] = include_bytes!("../shaders/ao.frag.spv");
static AO_BLUR: &[u8] = include_bytes!("../shaders/ao_blur.frag.spv");
static OUTLINE: &[u8] = include_bytes!("../shaders/outline.frag.spv");
static SCENE: &[u8] = include_bytes!("../shaders/scene.frag.spv");
static DOF_PREFILTER: &[u8] = include_bytes!("../shaders/dof_prefilter.frag.spv");
static DOF_BLUR: &[u8] = include_bytes!("../shaders/dof_blur.frag.spv");
static DOF_POST: &[u8] = include_bytes!("../shaders/dof_post.frag.spv");
static DOF_COMPOSITE: &[u8] = include_bytes!("../shaders/dof_composite.frag.spv");
static MOTION_BLUR: &[u8] = include_bytes!("../shaders/motion_blur.frag.spv");
static STREAK: &[u8] = include_bytes!("../shaders/streak.frag.spv");

/// The fragment stage `id` runs.
pub(crate) fn fragment(id: PipelineId) -> &'static [u8] {
    match id {
        PipelineId::UberMid | PipelineId::UberOut => UBER,
        PipelineId::FxaaMid | PipelineId::FxaaOut => FXAA,
        PipelineId::SharpenMid | PipelineId::SharpenOut => SHARPEN,
        PipelineId::StyliseOut => STYLISE,
        PipelineId::BloomPrefilter => BLOOM_PREFILTER,
        PipelineId::BloomDown => BLOOM_DOWN,
        PipelineId::BloomUp => BLOOM_UP,
        PipelineId::Luma => LUMA,
        PipelineId::LumaReduce => LUMA_REDUCE,
        PipelineId::Exposure => EXPOSURE,
        PipelineId::Ao => AO,
        PipelineId::AoBlur => AO_BLUR,
        PipelineId::Outline => OUTLINE,
        PipelineId::Scene => SCENE,
        PipelineId::DofPrefilter => DOF_PREFILTER,
        PipelineId::DofBlur => DOF_BLUR,
        PipelineId::DofPost => DOF_POST,
        PipelineId::DofComposite => DOF_COMPOSITE,
        PipelineId::MotionBlur => MOTION_BLUR,
        PipelineId::Streak => STREAK,
    }
}
