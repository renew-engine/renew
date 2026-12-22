//! Rigid clusters: dynamic bodies welded together, solved for a step as one rigid body.
//!
//! A weld (`JointKind::Fixed`) between two moving bodies holds them as one piece. Solved as a
//! joint it is a set of six stiff rows, and an assembly of many welded parts (a wall of
//! bricks, a vehicle frame) is a large, densely coupled system that has to be factored
//! again whenever its parts turn. Instead, the bodies that closed welds
//! hold together are gathered into a cluster each step and given to the solver as a single
//! body with their combined mass, centre of mass, inertia, momentum and loads; afterwards
//! every part takes the pose and velocity of that body's rigid motion. Contacts and other
//! joints act on the cluster through the lever arms of the part they touch.
//!
//! The parts keep their own records (and collisions, sleep state and events) between steps.
//! A cluster is formed afresh every step from the welds that qualify, so removing a weld,
//! breaking it or making a part ineligible splits the cluster from the next
//! step on. The parts' relative poses are taken from the welds' frames along a spanning tree
//! of the cluster, so they cannot drift apart however long the cluster spins.

use crate::body::{AxisLocks, Body, BodyKind};
use crate::joint::JointKind;
use crate::math::length;
use crate::world::World;
use renew_fixed::{Fixed, Transform3};

/// No cluster.
pub(crate) const NONE: u32 = u32::MAX;

/// The largest gap (metres) between a weld's two anchors at which it is merged. A weld
/// further open than this (one just created between parts that do not sit where its frames
/// say) is solved as a joint until it has pulled them into place.
const MERGE_GAP: Fixed = Fixed::from_ratio(1, 1000);

/// The largest turn (radians) between a weld's two frames at which it is merged.
const MERGE_TURN: Fixed = Fixed::from_ratio(1, 100);

/// The clusters of one step (working memory, rebuilt every step; holds no state).
#[derive(Debug, Default)]
pub(crate) struct Clusters {
    /// Per body slot: the root body (lowest slot) of its cluster, or [`NONE`].
    pub(crate) root: Vec<u32>,
    /// Per body slot: the index of its cluster (into `ranges`), or [`NONE`].
    pub(crate) cluster: Vec<u32>,
    /// Per body slot: its pose relative to its cluster root's pose.
    pub(crate) rel: Vec<Transform3>,
    /// Per joint slot: whether the joint lies inside one cluster (and so is not solved).
    pub(crate) internal: Vec<bool>,
    /// Members of every cluster, root first then in the order the spanning tree reached
    /// them; each cluster's members are contiguous.
    pub(crate) members: Vec<u32>,
    /// Per cluster: its range in `members`.
    pub(crate) ranges: Vec<(u32, u32)>,
    /// Per body slot: whether it may be merged this step.
    mergeable: Vec<bool>,
    /// Welds that may be merged, in both directions: (body, other body, joint), sorted.
    pub(crate) links: Vec<(u32, u32, u32)>,
    pub(crate) breakable: bool,
}

/// Whether a body may be part of a cluster: an awake dynamic body with no axis locks, no
/// speed caps of its own and a mass the number format holds unscaled.
fn mergeable(body: &Body) -> bool {
    body.kind == BodyKind::Dynamic
        && !body.sleeping
        && body.locks == AxisLocks::NONE
        && body.max_linear_velocity <= Fixed::ZERO
        && body.max_angular_velocity <= Fixed::ZERO
        && i128::from(body.mass_fine.0) == i128::from(body.mass.to_bits()) << 16
}

impl World {
    /// Gathers this step's clusters into `c`.
    pub(crate) fn find_clusters(&self, c: &mut Clusters) {
        let bodies = self.bodies.slot_count();
        c.root.clear();
        c.root.resize(bodies, NONE);
        c.cluster.clear();
        c.cluster.resize(bodies, NONE);
        c.rel.clear();
        c.rel.resize(bodies, Transform3::IDENTITY);
        c.internal.clear();
        c.internal.resize(self.joints.slot_count(), false);
        c.members.clear();
        c.ranges.clear();
        c.mergeable.clear();
        c.mergeable.resize(bodies, false);
        for (index, _, body) in self.bodies.iter() {
            c.mergeable[index as usize] = mergeable(body);
        }
        c.links.clear();
        c.breakable = false;
        for (index, _, joint) in self.joints.iter() {
            if joint.broken || joint.kind != JointKind::Fixed {
                continue;
            }
            let (a, b) = (joint.body_a.index(), joint.body_b.index());
            if a == b || !c.mergeable[a as usize] || !c.mergeable[b as usize] {
                continue;
            }
            let (Some(ba), Some(bb)) = (self.bodies.at(a), self.bodies.at(b)) else {
                continue;
            };
            // One piece only where the parts share damping and gravity, and the weld holds.
            if ba.lin_damping != bb.lin_damping
                || ba.ang_damping != bb.ang_damping
                || ba.gravity_scale != bb.gravity_scale
            {
                continue;
            }
            let fa = ba.transform() * joint.frame_a;
            let fb = bb.transform() * joint.frame_b;
            if length(fb.translation - fa.translation) > MERGE_GAP
                || crate::math::rotation_between(fa.rotation, fb.rotation).length() > MERGE_TURN
            {
                continue;
            }
            c.breakable |= joint.break_force > Fixed::ZERO || joint.break_torque > Fixed::ZERO;
            c.links.push((a, b, index));
            c.links.push((b, a, index));
        }
        if c.links.is_empty() {
            return;
        }
        c.links.sort_unstable();
        // A spanning tree of each cluster, breadth first from its lowest slot.
        let mut k = 0;
        while k < c.links.len() {
            let start = c.links[k].0;
            if c.root[start as usize] != NONE {
                k += 1;
                continue;
            }
            let first = c.members.len();
            c.root[start as usize] = start;
            c.rel[start as usize] = Transform3::IDENTITY;
            c.members.push(start);
            let mut next = first;
            while next < c.members.len() {
                let p = c.members[next];
                next += 1;
                let from = c.links.partition_point(|l| l.0 < p);
                let mut l = from;
                while l < c.links.len() && c.links[l].0 == p {
                    let (_, q, j) = c.links[l];
                    l += 1;
                    if c.root[q as usize] != NONE {
                        continue;
                    }
                    let Some(joint) = self.joints.at(j) else {
                        continue;
                    };
                    // The weld holds `pose_p * frame_p` on `pose_q * frame_q`.
                    let (fp, fq) = if joint.body_a.index() == p {
                        (joint.frame_a, joint.frame_b)
                    } else {
                        (joint.frame_b, joint.frame_a)
                    };
                    c.root[q as usize] = start;
                    c.rel[q as usize] = c.rel[p as usize] * fp * fq.inverse();
                    c.members.push(q);
                }
            }
            let index = u32::try_from(c.ranges.len()).unwrap_or(NONE);
            for &m in &c.members[first..] {
                c.cluster[m as usize] = index;
            }
            c.ranges.push((
                u32::try_from(first).unwrap_or(u32::MAX),
                u32::try_from(c.members.len()).unwrap_or(u32::MAX),
            ));
            k += 1;
        }
        // Every merged weld, and any other joint between two parts of one cluster, is internal.
        for (index, _, joint) in self.joints.iter() {
            let (a, b) = (joint.body_a.index() as usize, joint.body_b.index() as usize);
            if let (Some(&ra), Some(&rb)) = (c.root.get(a), c.root.get(b)) {
                if ra != NONE && ra == rb {
                    c.internal[index as usize] = true;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BodyDesc, JointDesc};
    use renew_fixed::Vec3;

    #[test]
    fn reversed_weld_splits_when_gravity_scales_diverge() -> Result<(), crate::RigidError> {
        let mut world = World::default();
        let a = world.create_body(&BodyDesc::dynamic());
        let b = world.create_body(&BodyDesc::dynamic().at(Vec3::X));
        let j = world.create_joint(
            &JointDesc::new(b, a, JointKind::Fixed).at_world(&world, Transform3::IDENTITY),
        )?;
        let mut c = Clusters::default();
        world.find_clusters(&mut c);
        assert!(c.internal[j.index() as usize]);
        assert_eq!(c.rel[b.index() as usize].translation, Vec3::X);

        assert!(world.set_gravity_scale(b, Fixed::ZERO));
        world.find_clusters(&mut c);
        assert!(!c.internal[j.index() as usize]);
        assert_eq!(c.members, [] as [u32; 0]);
        assert_eq!(c.root[a.index() as usize], NONE);
        assert_eq!(c.root[b.index() as usize], NONE);
        Ok(())
    }
}
