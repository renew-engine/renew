//! Motion over time: easing, keyframed curves, gradients, springs, tweens, timers and noise.
//!
//! Small pure functions and small state structs. Nothing here reads a
//! clock, draws a random number, or allocates while evaluating: time
//! arrives as `dt: f32` seconds from the caller, randomness as a number
//! the caller drew, and only builders (`from_keys`, `append`, …) touch
//! the heap.
//!
//! # Contract
//!
//! - **Presentation side, `f32`.** Nothing in this crate may feed a
//!   deterministic simulation; it exists to make things *look* right.
//! - **Frame-rate independent.** Every `update(dt)` gives the same
//!   trajectory whether it is called once with `dt` or many times with
//!   pieces of it — springs, second-order dynamics, smoothing, tweens
//!   and timers are all integrated in closed form — as long as the
//!   target does not change in between.
//! - **Normalised ranges.** Easings map `[0, 1]` to `[0, 1]` at the
//!   endpoints; coherent noise returns `[-1, 1]`; gradients take
//!   `[0, 1]`.
//! - **Colours are linear RGBA with straight alpha.**
//! - **Total for every number.** A time step that is not finite or is
//!   negative counts as zero; a duration that is not a number or is
//!   negative counts as zero and an infinite one never ends; a
//!   normalised position that is not a number reads as 0; a sample time
//!   or noise coordinate that is not finite reads as a stated default.
//!   Nothing panics or hangs, no count handed back exceeds a million
//!   per call, and an object given one bad number is healthy
//!   afterwards.
//!
//! ```
//! use renew_curve::{Basis, Curve, Ease, Fractal, Gradient, Key, MinMaxCurve, Noise, Spring, Tween};
//! use renew_math::Color;
//!
//! // Authored shapes: a size curve and a colour ramp over a lifetime.
//! let size = Curve::from_keys(vec![Key::new(0.0, 0.0f32), Key::new(0.2, 1.0), Key::new(1.0, 0.0)]);
//! let colour = Gradient::two(Color::WHITE, Color::TRANSPARENT);
//! let speed = MinMaxCurve::Between(2.0, 5.0);
//! let age = 0.2;
//! assert!((size.sample(age) - 1.0).abs() < 1e-6);
//! assert!((colour.sample(age).a - 0.8).abs() < 1e-6);
//! assert!((speed.evaluate(age, 0.5) - 3.5).abs() < 1e-6); // the caller drew 0.5
//!
//! // Things that move: a tween reports what happened, a spring chases.
//! let mut tween = Tween::new(0.0f32, 1.0, 0.3).with_ease(Ease::BackOut);
//! let events = tween.update(0.3);
//! assert!(events.finished && (tween.value() - 1.0).abs() < 1e-5);
//! let mut spring = Spring::critical(0.0f32, 4.0);
//! spring.target = 1.0;
//! assert!(spring.update(1.0) > 0.99);
//!
//! // Noise is a pure function of a seed and a position.
//! let n = Noise::new(7).fbm3(Basis::Perlin, 0.3, 1.7, -2.2, &Fractal::default());
//! assert!((-1.0..=1.0).contains(&n));
//! ```

// Diagnostics go through sinks; the standard output macros are banned in
// this crate by construction, not convention.
#![deny(clippy::print_stdout, clippy::print_stderr)]

mod animatable;
mod curve;
pub mod ease;
mod gradient;
pub mod noise;
mod num;
mod shake;
mod spring;
mod time;
mod tween;

pub use animatable::Animatable;
pub use curve::{Curve, CurveCursor, CurveError, DEFAULT_WEIGHT, Interp, Key, TangentMode, Wrap};
pub use ease::{Ease, StepPosition};
pub use gradient::{AlphaKey, ColorKey, Gradient, GradientMode, MinMaxCurve, MinMaxGradient};
pub use noise::{Basis, Cell, Distance, Fractal, Noise};
pub use shake::{Shake, ShakeSample};
pub use spring::{
    SecondOrder, Spring, SpringQuat, damp_factor, exp_smooth, smooth_damp, smooth_damp_angle,
    smooth_damp_vec2, smooth_damp_vec3,
};
pub use time::{Cooldown, Stopwatch, TimeScale, TimeScaleLayer, Timer};
pub use tween::{
    ClipId, ClipState, Repeat, Sequence, Span, Timeline, TimelineEvent, Tween, TweenEvents,
};
