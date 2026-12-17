//! Post-processing over a rendered scene: the chain of full-screen passes
//! between scene light and the picture on screen.
//!
//! A [`PostStack`] owns every pipeline, intermediate image and parameter
//! block of the chain. The renderer hands it the scene as render images —
//! colour, and optionally depth and normals — and receives the passes to
//! append to its frame, the last of which writes the final target.
//! Effects are switched and tuned through [`PostSettings`], plain data
//! with shippable defaults; an effect that is off adds no pass.
//!
//! ```ignore
//! let mut post = PostStack::new(&device, &PostDesc::new(target.surface_format()))?;
//! post.bind(&PostInputs { color: &scene, depth: Some(&depth), normals: None,
//!                         normal_space: NormalSpace::View }, output_extent)?;
//! // each frame
//! post.prepare(&device, &settings, &camera, dt)?;
//! let post_passes = post.passes(&Target::Surface);
//! // frame.writes gains `post.buffer_write()`;
//! // frame.passes gains `post_passes.as_slice()` after the passes that rendered the scene
//! ```
//!
//! # Contract
//!
//! - The frame must have rendered every bound input, storing it, before
//!   the chain's passes. The chain never writes into its inputs.
//! - Every frame that was prepared is rendered: a later frame may read an
//!   image an earlier one wrote (exposure history).
//! - One stack serves one output target and one set of bound inputs.
//! - Conventions are the engine's: linear colour, depth reversed with the
//!   far plane and empty sky at zero, clip-space Y down, a camera looking
//!   down its local -Z, metres.

#![deny(clippy::print_stdout, clippy::print_stderr)]

mod blend;
mod error;
mod globals;
mod lut;
mod plan;
mod sanitize;
mod settings;
mod shaders;
mod stack;

pub use error::PostError;
pub use globals::PostCamera;
pub use lut::{CubeError, Lut3d, MAX_LUT_SIZE, MIN_LUT_SIZE};
pub use plan::MAX_POST_PASSES;
pub use settings::{
    AmbientOcclusion, Bloom, ChromaticAberration, ColorBlind, ColorBlindMode, ColorGrading,
    DebugView, DepthOfField, Dither, Exposure, ExposureMode, FilmGrain, FocusMode, Fog, FogMode,
    Fxaa, LensDistortion, LightStreaks, LutSpace, MAX_PALETTE_COLORS, Metering, MotionBlur,
    Outline, Palette, PaletteMode, PostSettings, RadialBlur, ScreenFade, ScreenFlash, Sharpen,
    Stylise, Tonemap, TonemapOperator, Vignette,
};
pub use stack::{NormalSpace, PostDesc, PostInputs, PostPasses, PostStack};
