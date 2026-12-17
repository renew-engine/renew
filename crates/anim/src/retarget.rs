//! Moving poses between skeletons and across the body's mirror plane.
//!
//! Both work in model space against the rest pose, so they do not care how
//! each skeleton orients its joints' local axes — only that the two rest
//! poses show the same stance (for mirroring: that the rest pose is
//! symmetric).

use renew_fixed::{Fixed, Quat, Vec3};

use crate::clip::{Clip, Interpolation, RawChannel, Target};
use crate::error::AnimError;
use crate::math::{self, Trs};
use crate::skeleton::{ModelPose, Pose, Skeleton};

/// Model-space rotation of every joint, composed from local rotations.
fn model_rotations(skeleton: &Skeleton, locals: &[Trs], out: &mut Vec<Quat>) {
    out.clear();
    for (joint, local) in locals.iter().enumerate().take(skeleton.joint_count()) {
        let rotation = match skeleton.parent(joint) {
            Some(p) => math::quat_mul(out[p], local.rotation),
            None => local.rotation,
        };
        out.push(rotation);
    }
}

/// Plays one skeleton's poses on another by joint-name mapping.
///
/// Each mapped joint takes the source joint's model-space rotation *away
/// from its rest pose* and applies it to the target's rest pose, which
/// compensates for differing rest orientations and local axes. Bone
/// lengths stay the target's own. Every mapped joint also carries the
/// source joint's *movement away from its rest translation* — the root's
/// travel, the pelvis dropping into a crouch — scaled by one ratio for the
/// whole skeleton: how tall the mapped part of the target stands at rest
/// against the same part of the source. Unmapped target joints keep their
/// rest transform.
#[derive(Clone, Debug)]
pub struct Retargeter {
    /// Source joint for each target joint.
    map: Vec<Option<usize>>,
    source_rest_inverse: Vec<Quat>,
    target_rest: Vec<Quat>,
    scale: Fixed,
    source_model: Vec<Quat>,
    target_model: Vec<Quat>,
}

/// How big a set of joints stands at rest: its height, or failing that
/// (everything at one height) its widest spread.
fn rest_size(skeleton: &Skeleton, joints: impl Iterator<Item = usize> + Clone) -> Fixed {
    let mut model = ModelPose::new(skeleton.joint_count());
    model.compute(skeleton, &Pose::from_rest(skeleton));
    let positions = joints.map(|j| model.position(j));
    let Some(first) = positions.clone().next() else {
        return Fixed::ZERO;
    };
    let (low, high) = positions
        .clone()
        .fold((first.y, first.y), |(low, high), p| {
            (low.min(p.y), high.max(p.y))
        });
    if high > low {
        return high - low;
    }
    positions.fold(Fixed::ZERO, |widest, p| widest.max((p - first).length()))
}

impl Retargeter {
    /// Maps joints by explicit `(source name, target name)` pairs.
    ///
    /// # Errors
    ///
    /// If a name does not exist in its skeleton.
    pub fn new(
        source: &Skeleton,
        target: &Skeleton,
        pairs: &[(&str, &str)],
    ) -> Result<Self, AnimError> {
        let mut map = vec![None; target.joint_count()];
        for (from, to) in pairs {
            let s = source
                .find(from)
                .ok_or_else(|| AnimError::UnknownName((*from).to_owned()))?;
            let t = target
                .find(to)
                .ok_or_else(|| AnimError::UnknownName((*to).to_owned()))?;
            map[t] = Some(s);
        }
        Ok(Self::from_map(source, target, map))
    }

    /// Maps every target joint to the source joint of the same name, where
    /// one exists.
    #[must_use]
    pub fn by_name(source: &Skeleton, target: &Skeleton) -> Self {
        let map = (0..target.joint_count())
            .map(|t| source.find(target.name(t)))
            .collect();
        Self::from_map(source, target, map)
    }

    fn from_map(source: &Skeleton, target: &Skeleton, map: Vec<Option<usize>>) -> Self {
        let mut source_rest = Vec::new();
        let mut target_rest = Vec::new();
        model_rotations(source, source.rest_pose(), &mut source_rest);
        model_rotations(target, target.rest_pose(), &mut target_rest);
        let source_size = rest_size(source, map.iter().flatten().copied());
        let target_size = rest_size(
            target,
            map.iter().enumerate().filter_map(|(t, s)| s.map(|_| t)),
        );
        let scale = if source_size > Fixed::ZERO && target_size > Fixed::ZERO {
            target_size.div_or(source_size, Fixed::ONE)
        } else {
            Fixed::ONE
        };
        Self {
            map,
            source_rest_inverse: source_rest.iter().map(|q| math::quat_conj(*q)).collect(),
            target_rest,
            scale,
            source_model: Vec::with_capacity(source.joint_count()),
            target_model: Vec::with_capacity(target.joint_count()),
        }
    }

    /// The scale applied to every carried translation: the target's rest
    /// size over the source's, measured over the mapped joints.
    #[must_use]
    pub fn height_ratio(&self) -> Fixed {
        self.scale
    }

    /// Replaces the translation scale, for rigs whose proportions make the
    /// measured ratio the wrong one (a long-legged target, say, matched on
    /// stride rather than height).
    pub fn set_scale(&mut self, scale: Fixed) {
        self.scale = scale;
    }

    /// Writes into `target_pose` the target skeleton's version of
    /// `source_pose`. The skeletons should be the ones given at
    /// construction; joints or poses beyond what was mapped then are left
    /// at rest rather than read out of range.
    pub fn retarget(
        &mut self,
        source: &Skeleton,
        target: &Skeleton,
        source_pose: &Pose,
        target_pose: &mut Pose,
    ) {
        model_rotations(source, source_pose.joints(), &mut self.source_model);
        target_pose.reset_to_rest(target);
        self.target_model.clear();
        for joint in 0..target.joint_count() {
            let parent_rotation = target
                .parent(joint)
                .and_then(|p| self.target_model.get(p).copied())
                .unwrap_or(Quat::IDENTITY);
            let local = &mut target_pose.joints_mut()[joint];
            let mapped =
                self.map.get(joint).copied().flatten().filter(|s| {
                    *s < self.source_model.len() && *s < self.source_rest_inverse.len()
                });
            let (Some(s), Some(rest)) = (mapped, self.target_rest.get(joint)) else {
                self.target_model
                    .push(math::quat_mul(parent_rotation, local.rotation));
                continue;
            };
            let delta = math::quat_mul(self.source_model[s], self.source_rest_inverse[s]);
            let model = math::quat_mul(delta, *rest);
            local.rotation = math::quat_mul(math::quat_conj(parent_rotation), model);
            self.target_model.push(model);
            // Movement away from rest, carried through model space.
            let travel = source_pose.joints()[s].translation - source.rest(s).translation;
            if travel != Vec3::ZERO {
                let source_parent = source
                    .parent(s)
                    .and_then(|p| self.source_model.get(p).copied())
                    .unwrap_or(Quat::IDENTITY);
                let in_model = math::rotate(source_parent, travel) * self.scale;
                local.translation += math::rotate(math::quat_conj(parent_rotation), in_model);
            }
        }
    }
}

fn mirror_rotation(q: Quat) -> Quat {
    Quat::new(q.x, -q.y, -q.z, q.w)
}

fn mirror_point(p: Vec3) -> Vec3 {
    Vec3::new(-p.x, p.y, p.z)
}

/// Mirrors poses across the model's YZ plane (left becomes right), turning
/// a left-footed kick into a right-footed one.
///
/// Each joint takes the mirrored model-space transform of its partner;
/// joints without a partner mirror onto themselves. The skeleton's rest
/// pose must be symmetric, but partners' local axes need not match: the
/// difference is measured from the rest pose and compensated.
#[derive(Clone, Debug)]
pub struct MirrorMap {
    partner: Vec<usize>,
    correction: Vec<Quat>,
    rotations: Vec<Quat>,
    scales: Vec<Vec3>,
    mirrored: Vec<(Vec3, Quat, Vec3)>,
    model: ModelPose,
}

impl MirrorMap {
    /// Pairs joints by explicit `(left name, right name)` pairs.
    ///
    /// # Errors
    ///
    /// If a name does not exist.
    pub fn new(skeleton: &Skeleton, pairs: &[(&str, &str)]) -> Result<Self, AnimError> {
        let mut partner: Vec<usize> = (0..skeleton.joint_count()).collect();
        for (left, right) in pairs {
            let l = skeleton
                .find(left)
                .ok_or_else(|| AnimError::UnknownName((*left).to_owned()))?;
            let r = skeleton
                .find(right)
                .ok_or_else(|| AnimError::UnknownName((*right).to_owned()))?;
            partner[l] = r;
            partner[r] = l;
        }
        Ok(Self::from_partners(skeleton, partner))
    }

    /// Pairs joints whose names differ only by a side marker: with
    /// `("_l", "_r")`, `hand_l` pairs with `hand_r`. The marker may appear
    /// anywhere in the name; its first occurrence is replaced.
    #[must_use]
    pub fn by_marker(skeleton: &Skeleton, left: &str, right: &str) -> Self {
        let mut partner: Vec<usize> = (0..skeleton.joint_count()).collect();
        if !left.is_empty() {
            for joint in 0..skeleton.joint_count() {
                let name = skeleton.name(joint);
                if !name.contains(left) {
                    continue;
                }
                if let Some(other) = skeleton.find(&name.replacen(left, right, 1))
                    && other != joint
                {
                    partner[joint] = other;
                    partner[other] = joint;
                }
            }
        }
        Self::from_partners(skeleton, partner)
    }

    fn from_partners(skeleton: &Skeleton, partner: Vec<usize>) -> Self {
        let mut rest = Vec::new();
        model_rotations(skeleton, skeleton.rest_pose(), &mut rest);
        let correction = partner
            .iter()
            .enumerate()
            .map(|(joint, other)| {
                math::quat_mul(math::quat_conj(mirror_rotation(rest[*other])), rest[joint])
            })
            .collect();
        Self {
            partner,
            correction,
            rotations: Vec::with_capacity(skeleton.joint_count()),
            scales: Vec::with_capacity(skeleton.joint_count()),
            mirrored: Vec::with_capacity(skeleton.joint_count()),
            model: ModelPose::new(skeleton.joint_count()),
        }
    }

    /// The joint that `joint` swaps with (itself if unpaired).
    #[must_use]
    pub fn partner(&self, joint: usize) -> usize {
        self.partner.get(joint).copied().unwrap_or(joint)
    }

    /// Writes the mirror image of `input` into `out`. The skeleton should
    /// be the one the map was built for; a pose or skeleton of a different
    /// size is mirrored as far as the three agree and copied beyond that.
    pub fn mirror(&mut self, skeleton: &Skeleton, input: &Pose, out: &mut Pose) {
        let count = skeleton
            .joint_count()
            .min(input.len())
            .min(self.partner.len())
            .min(self.correction.len());
        out.copy_from(input);
        self.model.compute(skeleton, input);
        model_rotations(skeleton, input.joints(), &mut self.rotations);
        // Accumulated scale, to take translations back out of model space.
        self.scales.clear();
        for joint in 0..count {
            let own = input.joints()[joint].scale;
            let total = match skeleton.parent(joint) {
                Some(p) => self.scales[p].component_mul(own),
                None => own,
            };
            self.scales.push(total);
        }
        self.mirrored.clear();
        for joint in 0..count {
            // A partner outside what all three cover is no partner.
            let other = Some(self.partner[joint])
                .filter(|o| *o < count)
                .unwrap_or(joint);
            let position = mirror_point(self.model.position(other));
            let rotation = math::quat_mul(
                mirror_rotation(self.rotations[other]),
                self.correction[joint],
            );
            self.mirrored.push((position, rotation, self.scales[other]));
            let local = &mut out.joints_mut()[joint];
            local.scale = input.joints()[other].scale;
            if let Some(p) = skeleton.parent(joint) {
                let (parent_position, parent_rotation, parent_scale) = self.mirrored[p];
                let inverse = math::quat_conj(parent_rotation);
                let offset = math::rotate(inverse, position - parent_position);
                local.translation = Vec3::new(
                    offset.x.div_or(parent_scale.x, offset.x),
                    offset.y.div_or(parent_scale.y, offset.y),
                    offset.z.div_or(parent_scale.z, offset.z),
                );
                local.rotation = math::quat_mul(inverse, rotation);
            } else {
                local.translation = position;
                local.rotation = rotation;
            }
        }
    }
}

impl MirrorMap {
    /// Builds the mirror image of a clip as a clip of its own: the
    /// left-handed version of a right-handed action, made once at import
    /// instead of every tick.
    ///
    /// The clip is sampled `rate` times a second, each pose mirrored, and
    /// the result keyed linearly; channels that never leave the rest pose
    /// are dropped. Follow with [`Clip::reduced`] to thin the keys. Events
    /// and curves are copied unchanged. An additive clip (or a rate of
    /// zero or less) is returned as it is, since mirroring is defined on
    /// whole poses.
    ///
    /// # Errors
    ///
    /// [`AnimError::InvalidParameter`] if the clip is long enough, at this
    /// rate, to need more than [`crate::MAX_RESAMPLE_KEYS`] keys in a track,
    /// or more than [`crate::MAX_RESAMPLE_TOTAL_KEYS`] over the three tracks
    /// of every joint of the skeleton (all are sampled before the still ones
    /// are dropped). Nothing large is allocated before the check.
    pub fn mirror_clip(
        &mut self,
        skeleton: &Skeleton,
        clip: &Clip,
        rate: Fixed,
    ) -> Result<Clip, AnimError> {
        if clip.is_additive() || rate <= Fixed::ZERO {
            return Ok(clip.clone());
        }
        let count = skeleton.joint_count();
        let times = crate::clip_ops::uniform_times(clip.duration(), rate, count.saturating_mul(3))?;
        let keys = times.len();
        let mut tracks: Vec<[Vec<Fixed>; 3]> = (0..count)
            .map(|_| {
                [
                    Vec::with_capacity(keys * 3),
                    Vec::with_capacity(keys * 4),
                    Vec::with_capacity(keys * 3),
                ]
            })
            .collect();
        let mut pose = Pose::new(count);
        let mut mirrored = Pose::new(count);
        for t in &times {
            pose.reset_to_rest(skeleton);
            clip.sample_at(*t, &mut pose);
            self.mirror(skeleton, &pose, &mut mirrored);
            for (track, joint) in tracks.iter_mut().zip(mirrored.joints()) {
                let (p, q, s) = (joint.translation, joint.rotation, joint.scale);
                track[0].extend_from_slice(&[p.x, p.y, p.z]);
                track[1].extend_from_slice(&[q.x, q.y, q.z, q.w]);
                track[2].extend_from_slice(&[s.x, s.y, s.z]);
            }
        }
        let tolerance = Fixed::from_ratio(1, 10_000);
        let mut channels = Vec::new();
        for (joint, track) in tracks.into_iter().enumerate() {
            let rest = skeleton.rest(joint);
            let (p, q, s) = (rest.translation, rest.rotation, rest.scale);
            let rests: [&[Fixed]; 3] = [&[p.x, p.y, p.z], &[q.x, q.y, q.z, q.w], &[s.x, s.y, s.z]];
            let targets = [Target::Translation, Target::Rotation, Target::Scale];
            for ((values, rest), target) in track.into_iter().zip(rests).zip(targets) {
                // A rotation and its negation are the same rotation.
                let same = |sign: Fixed| {
                    values.chunks_exact(rest.len()).all(|key| {
                        key.iter()
                            .zip(rest)
                            .all(|(a, b)| (*a - *b * sign).abs() <= tolerance)
                    })
                };
                let still = same(Fixed::ONE) || (target == Target::Rotation && same(-Fixed::ONE));
                if still {
                    continue;
                }
                // A skeleton holds fewer than 65 535 joints, so this fits.
                let joint = u16::try_from(joint).unwrap_or(u16::MAX);
                channels.push(RawChannel {
                    joint,
                    target,
                    interpolation: Interpolation::Linear,
                    times: times.clone(),
                    values,
                });
            }
        }
        Ok(Clip::assemble(
            clip.name.clone(),
            clip.joint_count,
            Some(clip.duration()),
            false,
            channels,
            clip.raw_curves(),
            clip.events.clone(),
        ))
    }
}
