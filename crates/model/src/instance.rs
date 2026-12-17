//! One posed copy of a model: its local pose, model pose, node matrices
//! and skinning palettes, and the draws it adds to a frame.

use renew_anim::{ClipCursor, LoopMode, ModelPose, Pose};
use renew_fixed::Fixed;
use renew_math::Mat4;
use renew_render::{Frame, JointRange};

use crate::{Model, Rig};

/// One character or prop showing a [`Model`]: the pose buffers, the
/// model-space matrix of every node and the skinning palette of every
/// skin. Every buffer is sized when the instance is made; sampling,
/// updating and drawing allocate nothing after that.
///
/// The frame's order is: pose the joints ([`Instance::sample`], or write
/// [`Instance::pose_mut`] yourself), then [`Instance::update`], then
/// [`Instance::draw`].
#[derive(Clone, Debug)]
pub struct Instance {
    pose: Pose,
    model_pose: ModelPose,
    cursors: Vec<ClipCursor>,
    nodes: Vec<Mat4>,
    palette: Vec<Mat4>,
    /// Per skin: first matrix in `palette` and joint count.
    skins: Vec<(usize, usize)>,
}

impl Instance {
    /// An instance of `model` in its rest pose, already updated.
    #[must_use]
    pub fn new(model: &Model) -> Self {
        Self::from_rig(model.rig())
    }

    /// An instance of a rig with no GPU side, in its rest pose, already
    /// updated. [`Instance::draw`] needs the model the rig belongs to.
    #[must_use]
    pub fn from_rig(rig: &Rig) -> Self {
        let skeleton = rig.skeleton();
        let mut instance = Self {
            pose: Pose::from_rest(skeleton),
            model_pose: ModelPose::new(skeleton.joint_count()),
            cursors: rig.clips().iter().map(ClipCursor::new).collect(),
            nodes: vec![Mat4::IDENTITY; rig.node_count()],
            palette: vec![Mat4::IDENTITY; rig.palette_len()],
            skins: rig
                .skins()
                .iter()
                .map(|skin| (skin.first, skin.nodes.len()))
                .collect(),
        };
        instance.update_rig(rig);
        instance
    }

    /// Puts the instance back in the rest pose and forgets where the clips
    /// were sampled last, then updates.
    pub fn reset(&mut self, model: &Model) {
        let rig = model.rig();
        self.pose.reset_to_rest(rig.skeleton());
        for cursor in &mut self.cursors {
            cursor.reset();
        }
        self.update_rig(rig);
    }

    /// The local pose: one transform per joint, which is one per scene node.
    #[must_use]
    pub fn pose(&self) -> &Pose {
        &self.pose
    }

    /// The local pose, to drive it yourself: an
    /// [`Animator`](renew_anim::Animator), blends, procedural edits.
    /// Call [`Instance::update`] afterwards.
    #[must_use]
    pub fn pose_mut(&mut self) -> &mut Pose {
        &mut self.pose
    }

    /// The fixed-point model pose computed by the last update.
    #[must_use]
    pub fn model_pose(&self) -> &ModelPose {
        &self.model_pose
    }

    /// The local pose and the model pose together, for the solvers that
    /// edit one and keep the other in step (IK, spring bones). Call
    /// [`Instance::update`] afterwards.
    pub fn pose_and_model_mut(&mut self) -> (&mut Pose, &mut ModelPose) {
        (&mut self.pose, &mut self.model_pose)
    }

    /// Sets the local pose to the rest pose with one clip sampled over it,
    /// at `time` seconds of playback wrapped by `mode`. A clip index out of
    /// range leaves the rest pose.
    pub fn sample(&mut self, model: &Model, clip: usize, time: Fixed, mode: LoopMode) {
        self.sample_rig(model.rig(), clip, time, mode);
    }

    /// [`Instance::sample`] with the playback time in `f32` seconds.
    pub fn sample_f32(&mut self, model: &Model, clip: usize, seconds: f32, mode: LoopMode) {
        self.sample_rig(model.rig(), clip, Fixed::from_f32(seconds), mode);
    }

    /// [`Instance::sample`] against a rig with no GPU side.
    pub fn sample_rig(&mut self, rig: &Rig, clip: usize, time: Fixed, mode: LoopMode) {
        self.pose.reset_to_rest(rig.skeleton());
        let (Some(clip), Some(cursor)) = (rig.clips().get(clip), self.cursors.get_mut(clip)) else {
            return;
        };
        clip.sample(mode.wrap(time, clip.duration()), cursor, &mut self.pose);
    }

    /// Turns the local pose into the model pose, the model-space matrix of
    /// every node and every skin's palette.
    pub fn update(&mut self, model: &Model) {
        self.update_rig(model.rig());
    }

    /// [`Instance::update`] against a rig with no GPU side.
    pub fn update_rig(&mut self, rig: &Rig) {
        let skeleton = rig.skeleton();
        self.model_pose.compute(skeleton, &self.pose);
        for (joint, &node) in rig.node_of_joint_table().iter().enumerate() {
            if let Some(slot) = self.nodes.get_mut(node as usize) {
                *slot = Mat4::from_cols_array(&self.model_pose.matrix_f32(joint));
            }
        }
        for skin in rig.skins() {
            let end = skin.first + skin.nodes.len();
            let Some(out) = self.palette.get_mut(skin.first..end) else {
                continue;
            };
            for ((matrix, &node), inverse_bind) in
                out.iter_mut().zip(&skin.nodes).zip(&skin.inverse_bind)
            {
                let joint = self
                    .nodes
                    .get(node as usize)
                    .copied()
                    .unwrap_or(Mat4::IDENTITY);
                *matrix = joint * *inverse_bind;
            }
        }
    }

    /// A node's model-space matrix as of the last update.
    #[must_use]
    pub fn node_matrix(&self, node: u32) -> Option<Mat4> {
        self.nodes.get(node as usize).copied()
    }

    /// Every node's model-space matrix as of the last update, indexed like
    /// the scene's nodes.
    #[must_use]
    pub fn node_matrices(&self) -> &[Mat4] {
        &self.nodes
    }

    /// A skin's palette as of the last update: per joint, the joint's
    /// model-space matrix times its inverse bind matrix. Empty for a skin
    /// out of range.
    #[must_use]
    pub fn palette(&self, skin: usize) -> &[Mat4] {
        self.skins
            .get(skin)
            .and_then(|&(first, count)| self.palette.get(first..first + count))
            .unwrap_or(&[])
    }

    /// Adds a draw for every mesh node of the model, placed by
    /// `transform` (model space to world space). A skinned mesh pushes its
    /// skin's palette and is placed by `transform` alone (its own node's
    /// transform does not apply, as glTF defines); a rigid mesh is placed
    /// by `transform` times its node's matrix. Each material run uses
    /// [`Model::materials`].
    pub fn draw(&self, model: &Model, frame: &mut Frame, transform: Mat4) {
        let materials = model.materials();
        let mut last: Option<(usize, JointRange)> = None;
        for draw in model.draws() {
            if let Some(skin) = draw.skin {
                // Meshes deformed by the same skin share one palette.
                let joints = match last {
                    Some((pushed, range)) if pushed == skin => range,
                    _ => {
                        let range = frame.push_joints(self.palette(skin));
                        last = Some((skin, range));
                        range
                    }
                };
                frame.draw_model(
                    draw.mesh,
                    &draw.submeshes,
                    materials,
                    transform,
                    Some(joints),
                );
            } else {
                let node = self
                    .nodes
                    .get(draw.node as usize)
                    .copied()
                    .unwrap_or(Mat4::IDENTITY);
                frame.draw_model(
                    draw.mesh,
                    &draw.submeshes,
                    materials,
                    transform * node,
                    None,
                );
            }
        }
    }
}
