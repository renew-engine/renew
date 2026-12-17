//! Two-dimensional vector drawing on the GPU: shapes, images, text and
//! clipping, batched into draws.
//!
//! The crate has two halves. [`Canvas`] records one frame of draw commands
//! in painter's order and touches no GPU type, so it can be built, measured
//! and tested without a device. [`CanvasRenderer`] owns the pipelines,
//! buffers and textures and turns a recorded canvas into draws for a pass
//! the caller composes.
//!
//! # Contract
//!
//! - **Canvas units are logical pixels**, origin top-left, +X right, +Y
//!   down. [`Canvas::begin_frame`] takes the display scale; every edge is
//!   then anti-aliased over one *physical* pixel, whatever the transform.
//! - **Angles are radians**, zero along +X, positive clockwise on screen.
//! - **Colours are linear with straight alpha**; the canvas premultiplies.
//! - **Painter's order holds.** A later draw covers an earlier one;
//!   batching never reorders.
//! - **A steady frame allocates nothing.** Every buffer the recorder and
//!   the renderer use is kept between frames and only ever grows.
//! - **No clock, no files, no threads.** A frame is a function of the
//!   draw calls made on it.

// Diagnostics go through sinks; the standard output macros are banned in
// this crate by construction, not convention.
#![deny(clippy::print_stdout, clippy::print_stderr)]
// Geometry code converts between counts, indices and coordinates
// constantly; each conversion that could lose something is clamped or
// range-checked where it happens.
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::many_single_char_names,
    clippy::similar_names,
    clippy::too_many_lines,
    clippy::float_cmp
)]
// Hostile numbers are handled by construction: `max(..).min(..)` chains
// turn a NaN into a bound where `clamp` would pass it through (or panic
// on a NaN bound), and `!(x > 0.0)` is how a test that a NaN must fail is
// written.
#![allow(
    clippy::manual_clamp,
    clippy::neg_cmp_op_on_partial_ord,
    reason = "deliberate NaN handling, see above"
)]

mod affine;
mod canvas;
mod cells;
mod gpu;
#[cfg(test)]
mod hostile;
mod image;
mod instance;
mod mask;
mod paint;
mod path;
mod project;
mod raster;
mod tess;
#[cfg(test)]
#[path = "../tests/support/font.rs"]
mod test_font;
mod text;

pub use canvas::{Canvas, CanvasStats, ImageId, MAX_CLIP_MASKS};
pub use gpu::{CanvasError, CanvasRenderer, ImageSource};
pub use image::{FillMethod, ImageOptions, NineSlice};
pub use paint::{
    BlendMode, CornerRadii, Dash, FillRule, GradientSpread, GradientStop, GradientStops, Insets,
    LineCap, LineJoin, LinearGradient, MAX_GRADIENT_STOPS, Paint, RadialGradient, Shadow, Stroke,
    StrokeAlign, SweepGradient, Wobble,
};
pub use path::Path;
pub use project::{Anchor, project_point, project_point_scaled, project_point_view};
pub use tess::MeshVertex;
pub use text::{TextEffects, measure_text};
