//! Inverse kinematics and procedural adjustment: solvers that edit a pose
//! after animation has produced it.
//!
//! Every solver takes the local [`Pose`] and the [`ModelPose`] computed
//! from it, edits local rotations, and leaves the model pose up to date.
//! Targets are in model space. Rotations are composed along the chain, so
//! non-uniform scale above a solved joint is not accounted for.

use renew_fixed::{Angle, Fixed, Quat, Transform3, Vec3};

use crate::math::{self, Fnv};
use crate::skeleton::{ModelPose, Pose, Skeleton, model_rotation};

/// Applies a model-space rotation to one joint, in place, by rewriting its
/// local rotation. Does not refresh the model pose.
fn rotate_joint(skeleton: &Skeleton, pose: &mut Pose, joint: usize, delta: Quat) {
    if delta == Quat::IDENTITY {
        return;
    }
    let parent = model_rotation(skeleton, pose, skeleton.parent(joint));
    let Some(local) = pose.joints_mut().get_mut(joint) else {
        return;
    };
    // New model rotation is delta * parent * local.
    let in_parent = math::quat_mul(math::quat_conj(parent), math::quat_mul(delta, parent));
    local.rotation =
        math::normalize_raw(math::quat_bits(math::quat_mul(in_parent, local.rotation)));
}

/// Scales a rotation: `weight` of the way from identity to `q`.
fn partial(q: Quat, weight: Fixed) -> Quat {
    if weight >= Fixed::ONE {
        q
    } else if weight <= Fixed::ZERO {
        Quat::IDENTITY
    } else {
        Quat::IDENTITY.slerp(q, weight)
    }
}

/// A two-bone limb solve: an arm reaching for a handle, a leg planting a
/// foot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TwoBoneIk {
    /// The joint the limb hangs from (shoulder, hip).
    pub root: usize,
    /// The hinge (elbow, knee); must lie below `root`.
    pub mid: usize,
    /// The end (wrist, ankle); must lie below `mid`.
    pub tip: usize,
    /// Where the tip should be, in model space.
    pub target: Vec3,
    /// A model-space point the hinge bends towards. Without one the limb
    /// keeps the bend plane the animation gave it.
    pub pole: Option<Vec3>,
    /// If set, the tip joint's model-space rotation after the solve.
    pub tip_rotation: Option<Quat>,
    /// `0..=1`: how much of the solve to apply.
    pub weight: Fixed,
    /// Soft limit: the fraction of the limb's length over which reach eases
    /// out instead of snapping straight. Zero is a hard limit; 0.05–0.1
    /// removes the pop at full extension.
    pub soft: Fixed,
    /// How far the limb may lengthen to reach, as a ratio of its length.
    /// One means no stretch.
    pub max_stretch: Fixed,
}

impl TwoBoneIk {
    /// A full-weight solve with a hard limit, no pole and no stretch.
    #[must_use]
    pub const fn new(root: usize, mid: usize, tip: usize, target: Vec3) -> Self {
        Self {
            root,
            mid,
            tip,
            target,
            pole: None,
            tip_rotation: None,
            weight: Fixed::ONE,
            soft: Fixed::ZERO,
            max_stretch: Fixed::ONE,
        }
    }
}

/// Solves a two-bone limb analytically and returns whether the target was
/// within reach.
///
/// The hinge angle comes from the law of cosines; the bend plane from the
/// pole. Both bones are turned by the shortest arcs that realise the
/// solution, so twist along the bones stays as animated.
///
/// Returns `false` and leaves the pose alone when the limb is not one:
/// a joint out of range, `mid` not below `root` or `tip` not below `mid`
/// (joints in between are fine and stretch with the limb), a bone of no
/// length, or a target on the root itself. `weight` above one counts as
/// one, `soft` is held to `0..=0.9` and `max_stretch` to at least one.
#[expect(clippy::too_many_lines, reason = "one solve, read top to bottom")]
pub fn two_bone_ik(
    skeleton: &Skeleton,
    pose: &mut Pose,
    model: &mut ModelPose,
    ik: &TwoBoneIk,
) -> bool {
    let count = pose.len().min(model.len()).min(skeleton.joint_count());
    if ik.weight <= Fixed::ZERO || ik.root >= count || ik.mid >= count || ik.tip >= count {
        return false;
    }
    // The limb must hang together: mid below root, tip below mid.
    if ik.mid == ik.root
        || ik.tip == ik.mid
        || !skeleton.is_descendant(ik.mid, ik.root)
        || !skeleton.is_descendant(ik.tip, ik.mid)
    {
        return false;
    }
    let a = model.position(ik.root);
    let b = model.position(ik.mid);
    let c = model.position(ik.tip);
    let upper = (b - a).length();
    let lower = (c - b).length();
    if upper == Fixed::ZERO || lower == Fixed::ZERO {
        return false;
    }
    let Some((dir, distance)) = (ik.target - a).normalize_and_length() else {
        return false;
    };
    let chain = upper + lower;
    let limit = chain * ik.max_stretch.max(Fixed::ONE);
    let mut reach = distance;
    let soft = limit * ik.soft.max(Fixed::ZERO).min(Fixed::from_ratio(9, 10));
    if soft > Fixed::ZERO {
        let start = limit - soft;
        if distance > start {
            // Approaches the limit exponentially instead of hitting it.
            reach = start + soft * (Fixed::ONE - (-(distance - start)).div_or_zero(soft).exp());
        }
    }
    reach = reach.min(limit);
    let stretch = if reach > chain {
        reach.div_or(chain, Fixed::ONE)
    } else {
        Fixed::ONE
    };
    // The triangle is solved in proportions of the limb's length, so a
    // two-centimetre leg resolves as finely as a one-metre one.
    let upper_part = upper.div_or_zero(chain);
    let lower_part = lower.div_or_zero(chain);
    let reach_part = reach
        .div_or_zero(chain * stretch)
        .max((upper_part - lower_part).abs() + Fixed::from_ratio(1, 1024))
        .min(Fixed::ONE);
    let denominator = Fixed::TWO * upper_part * reach_part;
    if denominator <= Fixed::ZERO {
        // One bone is too small a part of the limb to resolve.
        return false;
    }
    let cos = ((upper_part * upper_part + reach_part * reach_part - lower_part * lower_part)
        .div_or_zero(denominator))
    .max(-Fixed::ONE)
    .min(Fixed::ONE);
    let sin = (Fixed::ONE - cos * cos).sqrt_or_zero();
    let toward = match ik.pole {
        Some(point) => point - a,
        None => b - a,
    };
    let bend = toward
        .reject_from_unit(dir)
        .normalize()
        .or_else(|| (b - a).reject_from_unit(dir).normalize())
        .unwrap_or_else(|| dir.any_orthonormal_pair().0);
    let upper_solved = upper * stretch;
    let new_mid = a + dir * (upper_solved * cos) + bend * (upper_solved * sin);
    let new_tip = a + dir * (reach_part * chain * stretch);

    let joints = pose.joints();
    let before = [
        joints[ik.root].rotation,
        joints[ik.mid].rotation,
        joints[ik.tip].rotation,
    ];

    // The arcs only need directions, so they are found before any bone is
    // lengthened.
    rotate_joint(skeleton, pose, ik.root, math::arc(b - a, new_mid - a));
    model.update_from(skeleton, pose, ik.root);
    rotate_joint(
        skeleton,
        pose,
        ik.mid,
        math::arc(
            model.position(ik.tip) - model.position(ik.mid),
            new_tip - new_mid,
        ),
    );
    if stretch != Fixed::ONE {
        // Every joint from the tip up to (not including) the root carries
        // part of the limb's length: roll and twist joints stretch too.
        let factor = math::lerp(Fixed::ONE, stretch, ik.weight.min(Fixed::ONE));
        let mut at = Some(ik.tip);
        while let Some(joint) = at {
            if joint == ik.root {
                break;
            }
            pose.joints_mut()[joint].translation *= factor;
            at = skeleton.parent(joint);
        }
    }
    model.update_from(skeleton, pose, ik.root);
    if ik.weight >= Fixed::ONE {
        // One corrective turn at the root takes out the rounding left over.
        rotate_joint(
            skeleton,
            pose,
            ik.root,
            math::arc(model.position(ik.tip) - a, new_tip - a),
        );
    }
    if let Some(rotation) = ik.tip_rotation {
        let parent = model_rotation(skeleton, pose, skeleton.parent(ik.tip));
        pose.joints_mut()[ik.tip].rotation = math::quat_mul(math::quat_conj(parent), rotation);
    }
    if ik.weight < Fixed::ONE {
        let joints = pose.joints_mut();
        for (joint, old) in [ik.root, ik.mid, ik.tip].into_iter().zip(before) {
            joints[joint].rotation = math::nlerp(old, joints[joint].rotation, ik.weight);
        }
    }
    model.update_from(skeleton, pose, ik.root);
    distance <= limit
}

/// One joint's share of an aim.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AimJoint {
    /// The joint to turn.
    pub joint: usize,
    /// `0..=1`: how much of the remaining error this joint takes. The last
    /// joint of a chain usually takes all of it.
    pub weight: Fixed,
    /// The most this joint may turn away from its animated rotation.
    pub max_angle: Angle,
}

/// Turns a chain of joints so that an axis of the effector points at a
/// target: a head and neck looking at something, a spine and arm aiming.
///
/// `joints` are visited in the order given (root-most first); each takes
/// its weighted share of what error remains, within its angle limit.
/// `local_axis` is the pointing axis in the effector joint's own space.
/// Weights are held to `0..=1`; joints out of range are skipped.
#[allow(clippy::too_many_arguments)]
pub fn aim_chain(
    skeleton: &Skeleton,
    pose: &mut Pose,
    model: &mut ModelPose,
    joints: &[AimJoint],
    effector: usize,
    local_axis: Vec3,
    target: Vec3,
    weight: Fixed,
) {
    if weight <= Fixed::ZERO || effector >= pose.len().min(model.len()) {
        return;
    }
    for aim in joints {
        if aim.joint >= pose.len() {
            continue;
        }
        let matrix = model.joint(effector);
        let pointing = matrix.apply_vector(local_axis);
        let wanted = target - matrix.translation;
        let full = math::arc(pointing, wanted);
        let share = partial(full, aim.weight.clamp(Fixed::ZERO, Fixed::ONE) * weight);
        let limited = Quat::IDENTITY.rotate_towards(share, aim.max_angle);
        rotate_joint(skeleton, pose, aim.joint, limited);
        model.update_from(skeleton, pose, aim.joint);
    }
}

/// Working memory for the chain solvers; reuse one to avoid allocation.
#[derive(Clone, Debug, Default)]
pub struct ChainScratch {
    positions: Vec<Vec3>,
    lengths: Vec<Fixed>,
}

impl ChainScratch {
    /// An empty scratch.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Loads the chain's joint positions and bone lengths. Returns false
    /// if the chain is not a parent-to-child run of at least two joints.
    fn load(&mut self, skeleton: &Skeleton, model: &ModelPose, chain: &[usize]) -> bool {
        if chain.len() < 2
            || chain.iter().any(|j| *j >= model.len())
            || chain
                .windows(2)
                .any(|w| skeleton.parent(w[1]) != Some(w[0]))
        {
            return false;
        }
        self.positions.clear();
        self.positions
            .extend(chain.iter().map(|j| model.position(*j)));
        self.lengths.clear();
        self.lengths
            .extend(self.positions.windows(2).map(|w| (w[1] - w[0]).length()));
        true
    }

    /// Turns each chain joint so its bone points along the solved positions.
    fn apply(&self, skeleton: &Skeleton, pose: &mut Pose, model: &mut ModelPose, chain: &[usize]) {
        for i in 0..chain.len() - 1 {
            let from = model.position(chain[i + 1]) - model.position(chain[i]);
            let to = self.positions[i + 1] - self.positions[i];
            rotate_joint(skeleton, pose, chain[i], math::arc(from, to));
            model.update_from(skeleton, pose, chain[i]);
        }
    }

    fn miss(&self, target: Vec3) -> Fixed {
        self.positions
            .last()
            .map_or(Fixed::MAX, |tip| (*tip - target).length())
    }

    /// A chain lying along one line, with the target on that same line,
    /// gives the solvers nothing to turn about: every arc they compute is
    /// the identity or a half turn. Such a chain is given a slight sideways
    /// bend first — always the same one for the same chain — so that it can
    /// fold.
    fn bend_if_collinear(&mut self, target: Vec3) {
        let root = self.positions[0];
        let Some(axis) = self
            .positions
            .windows(2)
            .find_map(|w| (w[1] - w[0]).normalize())
        else {
            return;
        };
        let off_axis =
            |v: Vec3| v.reject_from_unit(axis).length() > v.length() * Fixed::from_ratio(1, 256);
        if off_axis(target - root) || self.positions.windows(2).any(|w| off_axis(w[1] - w[0])) {
            return;
        }
        let side = axis.any_orthonormal_pair().0 * Fixed::from_ratio(1, 8);
        let mut previous = root;
        for i in 1..self.positions.len() {
            let direction = (self.positions[i] - previous).normalize_or(axis);
            previous = self.positions[i];
            self.positions[i] = self.positions[i - 1]
                + (direction + side).normalize_or(direction) * self.lengths[i - 1];
        }
    }
}

/// The most passes [`fabrik`] and [`ccd`] make whatever they are asked
/// for: a solve is bounded work.
pub const MAX_CHAIN_ITERATIONS: u32 = 64;

/// FABRIK: solves a chain of any length by reaching backwards from the
/// target and forwards from the root until the tip is within `tolerance`
/// or `iterations` run out. Returns whether it got there.
///
/// `chain` lists joints root-most first, each the parent of the next. The
/// first joint stays where it is. At most [`MAX_CHAIN_ITERATIONS`] passes
/// are made. A straight chain whose target lies on its own line is bent
/// slightly first so that it can fold.
#[allow(clippy::too_many_arguments)]
pub fn fabrik(
    skeleton: &Skeleton,
    pose: &mut Pose,
    model: &mut ModelPose,
    chain: &[usize],
    target: Vec3,
    iterations: u32,
    tolerance: Fixed,
    scratch: &mut ChainScratch,
) -> bool {
    if !scratch.load(skeleton, model, chain) {
        return false;
    }
    let n = scratch.positions.len();
    let root = scratch.positions[0];
    let total: Fixed = scratch.lengths.iter().copied().sum();
    let place = |from: Vec3, toward: Vec3, length: Fixed, fallback: Vec3| {
        from + (toward - from).normalize_or(fallback) * length
    };
    if (target - root).length() >= total {
        // Out of reach: the chain lies straight along the line to the target.
        let dir = (target - root).normalize_or(Vec3::Y);
        for i in 0..n - 1 {
            scratch.positions[i + 1] = scratch.positions[i] + dir * scratch.lengths[i];
        }
    } else {
        scratch.bend_if_collinear(target);
        for _ in 0..iterations.min(MAX_CHAIN_ITERATIONS) {
            if scratch.miss(target) <= tolerance {
                break;
            }
            scratch.positions[n - 1] = target;
            for i in (0..n - 1).rev() {
                scratch.positions[i] = place(
                    scratch.positions[i + 1],
                    scratch.positions[i],
                    scratch.lengths[i],
                    Vec3::Y,
                );
            }
            scratch.positions[0] = root;
            for i in 0..n - 1 {
                scratch.positions[i + 1] = place(
                    scratch.positions[i],
                    scratch.positions[i + 1],
                    scratch.lengths[i],
                    Vec3::Y,
                );
            }
        }
    }
    let reached = scratch.miss(target) <= tolerance;
    scratch.apply(skeleton, pose, model, chain);
    reached
}

/// Cyclic coordinate descent: turns each joint in turn, tip-most first, to
/// swing the tip towards the target. Tends to curl the end of the chain
/// first, which suits tails and tentacles. Returns whether the tip got
/// within `tolerance`.
///
/// `chain` lists joints root-most first, each the parent of the next. At
/// most [`MAX_CHAIN_ITERATIONS`] passes are made. A straight chain whose
/// target lies on its own line is bent slightly first so that it can fold.
#[allow(clippy::too_many_arguments)]
pub fn ccd(
    skeleton: &Skeleton,
    pose: &mut Pose,
    model: &mut ModelPose,
    chain: &[usize],
    target: Vec3,
    iterations: u32,
    tolerance: Fixed,
    scratch: &mut ChainScratch,
) -> bool {
    if !scratch.load(skeleton, model, chain) {
        return false;
    }
    let n = scratch.positions.len();
    // No joint turns more than this in one pass. Unlimited, a joint can
    // swing its whole sub-chain through a half turn, which folds the chain
    // flat onto itself and leaves nothing to turn about.
    let step = Angle::from_degrees(50);
    for _ in 0..iterations.min(MAX_CHAIN_ITERATIONS) {
        if scratch.miss(target) <= tolerance {
            break;
        }
        // A pass may fold the chain flat again; open it if so.
        scratch.bend_if_collinear(target);
        for i in (0..n - 1).rev() {
            let pivot = scratch.positions[i];
            let full = math::arc(scratch.positions[n - 1] - pivot, target - pivot);
            let turn = Quat::IDENTITY.rotate_towards(full, step);
            if turn == Quat::IDENTITY {
                continue;
            }
            for k in i + 1..n {
                // Rebuilding from the bone length keeps rounding from
                // stretching the chain over many iterations.
                let offset = math::rotate(turn, scratch.positions[k] - scratch.positions[k - 1]);
                scratch.positions[k] = scratch.positions[k - 1]
                    + offset.normalize_or(Vec3::Y) * scratch.lengths[k - 1];
            }
        }
    }
    let reached = scratch.miss(target) <= tolerance;
    scratch.apply(skeleton, pose, model, chain);
    reached
}

/// One leg and the ground under it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Foot {
    /// The thigh joint.
    pub hip: usize,
    /// The knee joint.
    pub knee: usize,
    /// The ankle joint.
    pub ankle: usize,
    /// Height of the ground under this foot, relative to the flat ground
    /// the animation was authored on (model-space Y, positive up).
    pub ground_height: Fixed,
    /// The ground's unit normal under this foot, in model space.
    pub ground_normal: Vec3,
    /// A model-space point the knee bends towards, if the animated bend
    /// plane should not be kept.
    pub pole: Option<Vec3>,
}

/// Limits and speeds for [`FootPlacement`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FootPlacementConfig {
    /// The joint moved to let the lower foot reach (pelvis or hips).
    pub pelvis: usize,
    /// The most the pelvis may drop, in metres. A size: the sign is
    /// ignored, so `0.3` and `-0.3` both allow 30 cm down.
    pub max_pelvis_drop: Fixed,
    /// The most the pelvis may rise, in metres. A size, as above.
    pub max_pelvis_raise: Fixed,
    /// The most an ankle may tilt to match the ground.
    pub max_ankle_angle: Angle,
    /// How fast the pelvis offset may change, metres per second (a size).
    pub pelvis_speed: Fixed,
    /// How fast a foot's offset may change, metres per second (a size).
    pub foot_speed: Fixed,
}

/// Plants feet on uneven ground: lowers the pelvis so the lowest foot can
/// reach, bends each leg to put its ankle at the animated height above its
/// own patch of ground, and tilts each ankle to the ground's slope.
///
/// The caller supplies the ground height and normal under each foot (from
/// whatever query its world offers); offsets are smoothed over time and are
/// part of the state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FootPlacement {
    config: FootPlacementConfig,
    pelvis_offset: Fixed,
    foot_offsets: Vec<Fixed>,
    primed: bool,
    /// Per-solve scratch: each ankle's animated position and rotation.
    animated: Vec<(Vec3, Quat)>,
}

impl FootPlacement {
    /// A placer for `foot_count` feet, starting with no offsets.
    #[must_use]
    pub fn new(config: FootPlacementConfig, foot_count: usize) -> Self {
        Self {
            config,
            pelvis_offset: Fixed::ZERO,
            foot_offsets: vec![Fixed::ZERO; foot_count],
            primed: false,
            animated: Vec::with_capacity(foot_count),
        }
    }

    /// Forgets the smoothed offsets; the next solve snaps to its targets.
    pub fn reset(&mut self) {
        self.pelvis_offset = Fixed::ZERO;
        self.foot_offsets.fill(Fixed::ZERO);
        self.primed = false;
    }

    /// The current smoothed pelvis offset, in metres (negative is down).
    #[must_use]
    pub fn pelvis_offset(&self) -> Fixed {
        self.pelvis_offset
    }

    /// Adjusts the pose for the ground under `feet`. `weight` scales the
    /// whole effect (ramp it down in the air); `dt` drives the smoothing
    /// and a negative `dt` is treated as zero. Any limits, speeds and
    /// ground values are accepted; feet naming joints that do not exist
    /// are skipped.
    pub fn solve(
        &mut self,
        skeleton: &Skeleton,
        pose: &mut Pose,
        model: &mut ModelPose,
        feet: &[Foot],
        weight: Fixed,
        dt: Fixed,
    ) {
        let count = pose.len().min(model.len());
        if feet.is_empty() || self.config.pelvis >= count {
            return;
        }
        self.foot_offsets.resize(feet.len(), Fixed::ZERO);
        let lowest = feet
            .iter()
            .map(|f| f.ground_height)
            .min()
            .unwrap_or(Fixed::ZERO);
        // Limits and speeds are sizes: whichever sign they were written
        // with, the pelvis may go that far down and that far up.
        let pelvis_target = lowest
            .max(-self.config.max_pelvis_drop.abs())
            .min(self.config.max_pelvis_raise.abs());
        let dt = dt.max(Fixed::ZERO);
        if self.primed {
            self.pelvis_offset = self
                .pelvis_offset
                .approach(pelvis_target, self.config.pelvis_speed.abs() * dt);
            for (offset, foot) in self.foot_offsets.iter_mut().zip(feet) {
                *offset = offset.approach(foot.ground_height, self.config.foot_speed.abs() * dt);
            }
        } else {
            self.pelvis_offset = pelvis_target;
            for (offset, foot) in self.foot_offsets.iter_mut().zip(feet) {
                *offset = foot.ground_height;
            }
            self.primed = true;
        }
        if weight <= Fixed::ZERO {
            return;
        }

        // Where animation put each ankle, before anything moves.
        self.animated.clear();
        self.animated.extend(feet.iter().map(|foot| {
            (
                model.position(foot.ankle),
                model_rotation(skeleton, pose, Some(foot.ankle)),
            )
        }));
        let up = Vec3::Y;
        let pelvis = self.config.pelvis;
        let parent = model_rotation(skeleton, pose, skeleton.parent(pelvis));
        let shift = up * (self.pelvis_offset * weight);
        pose.joints_mut()[pelvis].translation += math::rotate(math::quat_conj(parent), shift);
        model.update_from(skeleton, pose, pelvis);

        for (index, foot) in feet.iter().enumerate() {
            if foot.hip >= count || foot.knee >= count || foot.ankle >= count {
                continue;
            }
            let (ankle, animated) = self.animated[index];
            let tilt = Quat::IDENTITY.rotate_towards(
                partial(math::arc(up, foot.ground_normal), weight),
                self.config.max_ankle_angle,
            );
            let ik = TwoBoneIk {
                pole: foot.pole,
                tip_rotation: Some(math::quat_mul(tilt, animated)),
                ..TwoBoneIk::new(
                    foot.hip,
                    foot.knee,
                    foot.ankle,
                    ankle + up * (self.foot_offsets[index] * weight),
                )
            };
            two_bone_ik(skeleton, pose, model, &ik);
        }
    }

    /// FNV-1a over the smoothed offsets.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut h = Fnv::new();
        h.u32(u32::from(self.primed));
        h.fixed(self.pelvis_offset);
        h.usize(self.foot_offsets.len());
        for o in &self.foot_offsets {
            h.fixed(*o);
        }
        h.finish()
    }
}

/// A weight that moves towards a target at a limited rate: the ramp that
/// eases a hand reach (or any other procedural layer) in and out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WeightRamp {
    value: Fixed,
    target: Fixed,
    rate_in: Fixed,
    rate_out: Fixed,
}

impl WeightRamp {
    /// A ramp at zero that rises by `rate_in` and falls by `rate_out` per
    /// second.
    #[must_use]
    pub const fn new(rate_in: Fixed, rate_out: Fixed) -> Self {
        Self {
            value: Fixed::ZERO,
            target: Fixed::ZERO,
            rate_in,
            rate_out,
        }
    }

    /// Sets where the weight is heading, `0..=1`.
    pub fn set_target(&mut self, target: Fixed) {
        self.target = target.clamp(Fixed::ZERO, Fixed::ONE);
    }

    /// Moves the weight towards its target for `dt` seconds. A negative
    /// `dt` is treated as zero, and the rates as sizes.
    pub fn update(&mut self, dt: Fixed) {
        let rate = if self.target > self.value {
            self.rate_in
        } else {
            self.rate_out
        };
        self.value = self
            .value
            .approach(self.target, rate.abs() * dt.max(Fixed::ZERO));
    }

    /// The current weight, `0..=1`.
    #[must_use]
    pub const fn value(&self) -> Fixed {
        self.value
    }

    /// The current weight eased in and out (smoothstep), for feeding a
    /// solver's weight.
    #[must_use]
    pub fn eased(&self) -> Fixed {
        let t = self.value;
        t * t * (Fixed::from_int(3) - t - t)
    }
}

/// One bone of a [`SpringChain`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpringBone {
    /// The joint that swings.
    pub joint: usize,
    /// The bone's far end in the joint's own space (usually the child
    /// joint's rest translation). Its length sets the pendulum length.
    pub tip_offset: Vec3,
    /// Pull back towards the animated direction: acceleration per metre of
    /// displacement, in 1/s².
    pub stiffness: Fixed,
    /// Velocity damping, in 1/s.
    pub damping: Fixed,
    /// Constant acceleration in world space, m/s².
    pub gravity: Vec3,
    /// The most the bone may swing away from its animated direction.
    pub max_angle: Angle,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SpringState {
    tip: Vec3,
    velocity: Vec3,
}

/// Spring ("jiggle") bones: hair, tails, antennae, straps. Each bone's tip
/// is a damped point mass in world space pulled towards where animation
/// puts it, so the character's own movement makes it lag and swing.
///
/// List bones parent-first so a chain's links see their parent's swing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpringChain {
    bones: Vec<SpringBone>,
    state: Vec<SpringState>,
    primed: bool,
}

impl SpringChain {
    /// A chain at rest.
    #[must_use]
    pub fn new(bones: Vec<SpringBone>) -> Self {
        let state = vec![SpringState::default(); bones.len()];
        Self {
            bones,
            state,
            primed: false,
        }
    }

    /// Drops all motion; the next update starts from the animated pose.
    /// Call after teleporting the character.
    pub fn reset(&mut self) {
        self.primed = false;
    }

    /// Steps the springs by `dt` and swings the joints. `world_from_model`
    /// is the character's transform this tick.
    ///
    /// The step is implicit in both spring and damper, so it does not
    /// overshoot or grow however stiff the spring or long the step; a
    /// negative `dt` is treated as zero, negative stiffness and damping as
    /// zero, and bones naming joints that do not exist are skipped.
    pub fn update(
        &mut self,
        skeleton: &Skeleton,
        pose: &mut Pose,
        model: &mut ModelPose,
        world_from_model: Transform3,
        dt: Fixed,
    ) {
        // Time only runs forwards here.
        let dt = dt.max(Fixed::ZERO);
        let to_model = math::quat_conj(world_from_model.rotation);
        for (bone, state) in self.bones.iter().zip(&mut self.state) {
            if bone.joint >= pose.len().min(model.len()) {
                continue;
            }
            let matrix = model.joint(bone.joint);
            let origin = world_from_model.apply(matrix.translation);
            let rest_tip = world_from_model.apply(matrix.apply(bone.tip_offset));
            let Some((rest_dir, length)) = (rest_tip - origin).normalize_and_length() else {
                continue;
            };
            if !self.primed {
                *state = SpringState {
                    tip: rest_tip,
                    velocity: Vec3::ZERO,
                };
            }
            // Implicit in both the spring and the damper: the velocity is
            // solved for at the end of the step, which cannot overshoot
            // however stiff the spring or long the step.
            let stiffness = bone.stiffness.max(Fixed::ZERO);
            let pull = (rest_tip - state.tip) * stiffness + bone.gravity;
            let damp = Fixed::ONE + (bone.damping.max(Fixed::ZERO) + stiffness * dt) * dt;
            state.velocity = (state.velocity + pull * dt) / damp.max(Fixed::ONE);
            let moved = state.tip + state.velocity * dt;
            // Keep the bone's length, then its angle limit.
            let dir = (moved - origin).normalize_or(rest_dir);
            let swing = Quat::IDENTITY
                .rotate_towards(Quat::from_rotation_arc(rest_dir, dir), bone.max_angle);
            let tip = origin + swing.rotate(rest_dir) * length;
            if dt > Fixed::ZERO {
                // What the constraints took away is taken out of the velocity.
                state.velocity += (tip - moved) / dt;
            }
            state.tip = tip;
            let in_model =
                math::quat_mul(to_model, math::quat_mul(swing, world_from_model.rotation));
            rotate_joint(skeleton, pose, bone.joint, in_model);
            model.update_from(skeleton, pose, bone.joint);
        }
        self.primed = true;
    }

    /// FNV-1a over every tip's position and velocity.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut h = Fnv::new();
        h.u32(u32::from(self.primed));
        h.usize(self.state.len());
        for s in &self.state {
            h.vec3(s.tip);
            h.vec3(s.velocity);
        }
        h.finish()
    }
}

/// Turns one joint by a rotation expressed in model space: "lean the
/// chest ten degrees to the character's left", whatever the chest's own
/// axes are. Everything below the joint is carried along.
///
/// This and its siblings are the building blocks for animation written in
/// code. They edit the local pose only; recompute the [`ModelPose`]
/// afterwards.
pub fn rotate_in_model(skeleton: &Skeleton, pose: &mut Pose, joint: usize, delta: Quat) {
    rotate_joint(skeleton, pose, joint, delta);
}

/// Sets one joint's rotation in model space, leaving its position alone.
pub fn set_model_rotation(skeleton: &Skeleton, pose: &mut Pose, joint: usize, rotation: Quat) {
    let parent = model_rotation(skeleton, pose, skeleton.parent(joint));
    if let Some(local) = pose.joints_mut().get_mut(joint) {
        local.rotation = math::quat_mul(math::quat_conj(parent), rotation);
    }
}

/// Moves one joint by an offset expressed in model space (metres, with
/// scale above the joint not accounted for). Everything below is carried
/// along.
pub fn translate_in_model(skeleton: &Skeleton, pose: &mut Pose, joint: usize, offset: Vec3) {
    let parent = model_rotation(skeleton, pose, skeleton.parent(joint));
    if let Some(local) = pose.joints_mut().get_mut(joint) {
        local.translation += math::rotate(math::quat_conj(parent), offset);
    }
}
