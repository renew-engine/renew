//! Hand-over between animation and rigid-body characters: animation as
//! targets for joint drives, rigid bodies read back as a pose, and a
//! per-joint blend between the two.
//!
//! Nothing here knows a physics engine; rotations and transforms cross the
//! boundary as plain `renew_fixed` values.

use renew_fixed::{Fixed, Quat, Transform3, Vec3};

use crate::blend::blend_in_place;
use crate::math::{self};
use crate::skeleton::{JointMask, ModelPose, Pose, Skeleton, model_rotation};

/// The rotation of `joint` relative to its nearest ancestor in `driven`
/// (ascending), or in model space when it has none.
fn relative_rotation(skeleton: &Skeleton, pose: &Pose, driven: &[usize], joint: usize) -> Quat {
    let joints = pose.joints();
    let mut rotation = joints.get(joint).map_or(Quat::IDENTITY, |t| t.rotation);
    let mut at = skeleton.parent(joint);
    while let Some(j) = at {
        if driven.binary_search(&j).is_ok() {
            break;
        }
        if let Some(local) = joints.get(j) {
            rotation = math::quat_mul(local.rotation, rotation);
        }
        at = skeleton.parent(j);
    }
    rotation
}

/// Writes the target rotation for each driven joint: its rotation relative
/// to the nearest driven ancestor, which is what a joint drive between two
/// bodies wants. A driven joint with no driven ancestor gets its
/// model-space rotation.
///
/// `joints` lists the joints that have bodies, in ascending order; bodies
/// need not exist for every joint. Writes `min(joints.len(), out.len())`
/// targets.
pub fn drive_targets(skeleton: &Skeleton, pose: &Pose, joints: &[usize], out: &mut [Quat]) {
    for (target, joint) in out.iter_mut().zip(joints) {
        *target = relative_rotation(skeleton, pose, joints, *joint);
    }
}

/// Writes the angular velocity (radians per second, in the frame of the
/// nearest driven ancestor) that carries each driven joint from its target
/// in `previous` to its target in `current` over `dt`: the velocity term
/// of a drive that should track animation without lag. Zero when `dt` is
/// not positive.
pub fn drive_velocities(
    skeleton: &Skeleton,
    previous: &Pose,
    current: &Pose,
    dt: Fixed,
    joints: &[usize],
    out: &mut [Vec3],
) {
    for (velocity, joint) in out.iter_mut().zip(joints) {
        if dt <= Fixed::ZERO {
            *velocity = Vec3::ZERO;
            continue;
        }
        let before = relative_rotation(skeleton, previous, joints, *joint);
        let now = relative_rotation(skeleton, current, joints, *joint);
        let mut delta = math::quat_mul(now, math::quat_conj(before));
        if delta.w < Fixed::ZERO {
            delta = -delta;
        }
        *velocity = delta.to_scaled_axis() / dt;
    }
}

/// A rigid body's transform, expressed at the joint it stands for.
///
/// If the body's own frame is offset from the joint, apply that offset
/// before filling this in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BodySample {
    /// The joint the body stands for.
    pub joint: usize,
    /// The joint's transform in world space, as simulated.
    pub world: Transform3,
}

/// Rewrites a pose so its joints sit where rigid bodies put them: the
/// read-back half of a ragdoll or an active physical character.
///
/// `bodies` must be in ascending joint order. Every body sets its joint's
/// rotation. The first (root-most) body also sets its joint's position;
/// the others keep their animated bone offsets unless `all_translations`
/// is set, which follows the bodies exactly at the price of bones
/// stretching by whatever error the physics joints carry. Joints without
/// a body keep their local transform and so follow their parents.
///
/// `model` is left holding the resulting model-space pose. Bodies out of
/// order, or naming joints the pose does not have, are skipped.
pub fn adopt_bodies(
    skeleton: &Skeleton,
    pose: &mut Pose,
    model_from_world: Transform3,
    bodies: &[BodySample],
    all_translations: bool,
    model: &mut ModelPose,
) {
    if model.len() != skeleton.joint_count() {
        *model = ModelPose::new(skeleton.joint_count());
    }
    let mut clean = 0;
    for (index, body) in bodies.iter().enumerate() {
        if body.joint >= pose.len() || body.joint < clean {
            continue;
        }
        // Bring the model pose up to this joint's parent.
        model.update_range(skeleton, pose, clean, body.joint);
        clean = body.joint;
        let target = math::rigid_mul(model_from_world, body.world);
        let parent = skeleton.parent(body.joint);
        let parent_rotation = model_rotation(skeleton, pose, parent);
        let translation = if index == 0 || all_translations {
            match parent {
                Some(p) => model
                    .joint(p)
                    .inverse()
                    .map(|m| m.apply(target.translation)),
                None => Some(target.translation),
            }
        } else {
            None
        };
        let local = &mut pose.joints_mut()[body.joint];
        local.rotation = math::quat_mul(math::quat_conj(parent_rotation), target.rotation);
        if let Some(t) = translation {
            local.translation = t;
        }
    }
    model.update_range(skeleton, pose, clean, usize::MAX);
}

/// `out` = the animated pose with each joint pulled towards the physical
/// pose by that joint's weight in `physical_weight` (0 keeps animation, 1
/// takes physics): a hit reaction on one arm, a limp leg, a full ragdoll
/// blending back to a get-up animation.
pub fn blend_physical(
    out: &mut Pose,
    animated: &Pose,
    physical: &Pose,
    physical_weight: &JointMask,
) {
    out.copy_from(animated);
    blend_in_place(out, physical, Fixed::ONE, Some(physical_weight));
}
