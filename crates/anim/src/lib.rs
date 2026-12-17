//! Deterministic skeletal animation: skeletons, clips, blending, state machines and inverse kinematics.
//!
//! Everything here is fixed-point, so a pose is reproducible bit for bit:
//! simulations (physically driven characters, lockstep multiplayer) can
//! consume poses directly, and a renderer converts to `f32` at the edge
//! with [`ModelPose::palette`] or [`ModelPose::matrix_f32`].
//!
//! The pieces, in the order data flows through them:
//!
//! - [`Skeleton`]: joints in parent-before-child order, rest pose, inverse
//!   bind matrices, sockets. [`JointMask`] selects part of one.
//! - [`Clip`]: keyframed channels, scalar curves and events, sampled into a
//!   caller-owned [`Pose`].
//! - Blending: [`blend`], [`add`], blend spaces, cross-fades, sync tracks,
//!   inertialisation.
//! - [`Graph`] and [`Animator`]: the state machine that decides what plays.
//! - Solvers that adjust a pose procedurally: two-bone IK, aim, FABRIK, CCD,
//!   foot placement, spring bones.
//! - [`ModelPose`]: local transforms multiplied out to model space.
//!
//! # Example
//!
//! ```
//! use renew_anim::{ClipBuilder, ClipCursor, Interpolation, LoopMode, ModelPose, Pose,
//!     SkeletonBuilder, Trs};
//! use renew_fixed::{Angle, Fixed, Quat, Vec3};
//!
//! # fn main() -> Result<(), renew_anim::AnimError> {
//! // A two-joint limb: a hip, and a knee half a metre below it.
//! let mut builder = SkeletonBuilder::new();
//! let hip = builder.joint("hip", None, Trs::from_translation(Vec3::from_ints(0, 1, 0)))?;
//! let below = Vec3::new(Fixed::ZERO, -Fixed::HALF, Fixed::ZERO);
//! let knee = builder.joint("knee", Some(hip), Trs::from_translation(below))?;
//! let skeleton = builder.build()?;
//!
//! // The hip swings a quarter turn forwards over one second.
//! let swing = Quat::from_axis_angle(Vec3::X, Angle::QUARTER);
//! let mut clip = ClipBuilder::new("swing", skeleton.joint_count());
//! clip.rotation(
//!     hip,
//!     Interpolation::Linear,
//!     &[Fixed::ZERO, Fixed::ONE],
//!     &[Quat::IDENTITY, swing],
//! )?;
//! let clip = clip.build()?;
//!
//! // Every tick: sample into a pose the caller owns, then go to model space.
//! let mut pose = Pose::from_rest(&skeleton);
//! let mut cursor = ClipCursor::new(&clip);
//! let mut model = ModelPose::new(skeleton.joint_count());
//! let time = LoopMode::Loop.wrap(Fixed::from_ratio(5, 2), clip.duration());
//! clip.sample(time, &mut cursor, &mut pose);
//! model.compute(&skeleton, &pose);
//!
//! // A mesh skinned to the skeleton takes the palette; a mesh simply
//! // parented to the knee takes that joint's matrix.
//! let mut palette = [[0.0f32; 16]; 2];
//! model.palette(&skeleton, &mut palette);
//! let knee_matrix = model.matrix_f32(knee);
//! assert_eq!(knee_matrix[15].to_bits(), 1.0f32.to_bits());
//! # Ok(())
//! # }
//! ```

#![deny(clippy::print_stdout, clippy::print_stderr)]
#![deny(clippy::float_arithmetic)]

mod blend;
mod clip;
mod clip_ops;
mod codec;
mod error;
mod graph;
mod ik;
mod math;
mod physics;
mod retarget;
mod skeleton;

pub use blend::{
    BlendSpace1D, BlendSpace2D, BlendSpace2DMode, CrossFade, FadeCurve, InertialFilter,
    Inertializer, add, blend, blend_in_place, blend_weighted, difference,
};
pub use clip::{Clip, ClipBuilder, ClipCursor, ClipEvent, ClipPlayer, Interpolation, LoopMode};
pub use clip_ops::{
    MAX_RESAMPLE_KEYS, MAX_RESAMPLE_TOTAL_KEYS, RootMotion, SyncTrack, TimeWarp, Tolerance,
};
pub use error::AnimError;
pub use graph::{
    Animator, Condition, EvalCache, EvalScratch, FiredEvent, Graph, GraphBuilder, Interruption,
    LayerDesc, LayerMode, MAX_BLEND_SAMPLES, MachineId, Motion, ParamId, StateDesc, StateId,
    TransitionDesc,
};
pub use ik::{
    AimJoint, ChainScratch, Foot, FootPlacement, FootPlacementConfig, MAX_CHAIN_ITERATIONS,
    SpringBone, SpringChain, TwoBoneIk, WeightRamp, aim_chain, ccd, fabrik, rotate_in_model,
    set_model_rotation, translate_in_model, two_bone_ik,
};
pub use math::Trs;
pub use physics::{BodySample, adopt_bodies, blend_physical, drive_targets, drive_velocities};
/// The shared affine transform (linear part and translation) that model-space
/// joint matrices and inverse binds are stored as.
pub use renew_fixed::Affine3;
pub use retarget::{MirrorMap, Retargeter};
pub use skeleton::{JointMask, ModelPose, Pose, Skeleton, SkeletonBuilder, Socket};

#[cfg(test)]
mod tests;

#[cfg(test)]
mod gap_tests;
