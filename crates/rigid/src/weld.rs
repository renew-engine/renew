//! Reactions in a breakable rigid cluster.
//!
//! The outside world sees one body. Inside it, every part must receive its change
//! in momentum less the impulse already delivered by external forces, joints and
//! contacts. Measure moments about the cluster centre so sending a load from
//! one member to the next conserves both linear and angular impulse.
//!
//! On a tree, summing from the leaves gives the unique weld loads. In a loop,
//! any circulation is also an equilibrium. Share the load by minimizing the sum
//! of squared edge loads: subtract the mean around each fundamental cycle,
//! in alternating order. Each pass lowers that sum, and even with a finite
//! sweep budget the forces and moments still balance at every node.

use crate::cluster::{Clusters, NONE};
use crate::handle::JointHandle;
use crate::math::length;
use crate::row::Row;
use crate::world::World;
use renew_fixed::{Fixed, Transform3, Vec3};

/// Force and moment impulses, both relative to the cluster centre.
#[derive(Clone, Copy, Debug, Default)]
struct Wrench {
    linear: Vec3,
    angular: Vec3,
}

impl Wrench {
    fn add(&mut self, w: Self, reverse: bool) {
        if reverse {
            self.linear -= w.linear;
            self.angular -= w.angular;
        } else {
            self.linear += w.linear;
            self.angular += w.angular;
        }
    }
}

/// A spanning-tree edge directed toward the root.
#[derive(Clone, Copy, Debug, Default)]
struct Branch {
    parent: u32,
    joint: u32,
    depth: u32,
}

#[derive(Debug, Default)]
pub(crate) struct WeldLoads {
    /// Required impulses on each part.
    parts: Vec<Wrench>,
    /// Total linear and angular velocity lost to damping, per cluster.
    drag: Vec<(Vec3, Vec3)>,
    /// End poses relative to the final centre, in world axes.
    poses: Vec<Transform3>,
    /// Impulse delivered to the higher of a weld's two body slots.
    welds: Vec<Wrench>,
    branch: Vec<Branch>,
    /// Non-tree edges in the weld graph.
    chords: Vec<(u32, u32, u32)>,
    /// One cycle: joint slot and whether to traverse it backwards.
    cycle: Vec<(u32, bool)>,
}

impl WeldLoads {
    pub(crate) fn begin(&mut self, clusters: &Clusters) {
        self.drag.clear();
        self.drag
            .resize(clusters.ranges.len(), (Vec3::ZERO, Vec3::ZERO));
        self.poses.resize(clusters.root.len(), Transform3::IDENTITY);
        self.parts.clear();
        self.parts.resize(clusters.root.len(), Wrench::default());
        self.welds.clear();
        self.welds
            .resize(clusters.internal.len(), Wrench::default());
        self.branch.clear();
        self.branch.resize(
            clusters.root.len(),
            Branch {
                joint: NONE,
                ..Branch::default()
            },
        );
        self.chords.clear();
        // The spanning tree was walked in breadth-first order. A non-tree
        // neighbour already has a parent or is the root.
        for &a in &clusters.members {
            let from = clusters.links.partition_point(|l| l.0 < a);
            for &(_, b, j) in clusters.links[from..].iter().take_while(|l| l.0 == a) {
                let ba = self.branch[a as usize];
                let bb = self.branch[b as usize];
                if bb.joint == NONE && b != clusters.root[b as usize] {
                    self.branch[b as usize] = Branch {
                        parent: a,
                        joint: j,
                        depth: ba.depth + 1,
                    };
                } else if a < b && ba.joint != j && bb.joint != j {
                    self.chords.push((a, b, j));
                }
            }
        }
    }

    /// Each substep damps a different velocity. Using the last velocity
    /// for all of them attributes part of the drag to the welds.
    pub(crate) fn damped(&mut self, cluster: u32, linear: Vec3, angular: Vec3) {
        let drag = &mut self.drag[cluster as usize];
        drag.0 += linear;
        drag.1 += angular;
    }

    /// Subtract a row's applied impulse. Its angular Jacobians already
    /// contain the lever arms about the two clusters' centres of mass.
    pub(crate) fn external(&mut self, a: u32, b: u32, row: &Row, impulse: Fixed) {
        let linear = row.lin * impulse;
        self.parts[a as usize].linear += linear;
        self.parts[b as usize].linear -= linear;
        self.parts[a as usize].angular -= row.ang_a * impulse;
        self.parts[b as usize].angular -= row.ang_b * impulse;
    }

    /// Subtract free motion from each member's change in momentum.
    pub(crate) fn motion(
        &mut self,
        world: &World,
        part: u32,
        centre: Vec3,
        velocity: Vec3,
        spin: Vec3,
        pose: Transform3,
        h: Fixed,
        substeps: Fixed,
        cluster: u32,
    ) {
        let Some(b) = world.bodies.at(part) else {
            return;
        };
        self.poses[part as usize] = pose;
        let arm = pose.apply(b.local_com);
        let start = b.com - centre;
        let (drag_v, drag_w) = self.drag[cluster as usize];
        let dt = h * substeps;
        let free = world.config.gravity * b.gravity_scale * h * substeps;
        let linear = (velocity + spin.cross(arm) - b.lin_vel + drag_v + drag_w.cross(start) - free)
            * b.mass
            - b.force * dt;
        let inertia = b.inertia.rotated(&b.rotation.to_mat3());
        let delta = spin - b.ang_vel + drag_w;
        // The arm turns too. Measure the change in orbital momentum
        // r × m v at both ends of the step, relative to the moving centre.
        // Using just the starting arm would turn tension into a torque.
        let angular = inertia.mul_vec(delta).scale(Fixed::ONE) - b.torque * dt
            + start.cross(linear)
            + (arm - start).cross(spin.cross(arm) * b.mass);
        self.parts[part as usize].add(Wrench { linear, angular }, false);
    }

    /// A circulation changes no node's load. Subtract the signed mean to
    /// remove the component of the solution along this cycle.
    fn share(&mut self, (mut a, mut b, joint): (u32, u32, u32)) {
        self.cycle.clear();
        // Follow the chord backwards, then the path from a to b via the tree.
        self.cycle.push((joint, true));
        while a != b {
            let left = self.branch[a as usize];
            let right = self.branch[b as usize];
            if left.depth >= right.depth {
                self.cycle.push((left.joint, a > left.parent));
                a = left.parent;
            } else {
                self.cycle.push((right.joint, b < right.parent));
                b = right.parent;
            }
        }
        let mut sum = Wrench::default();
        for &(j, back) in &self.cycle {
            sum.add(self.welds[j as usize], back);
        }
        let n = Fixed::from_int(self.cycle.len() as i32);
        let div = |v: Vec3| Vec3::new(v.x / n, v.y / n, v.z / n);
        let mean = Wrench {
            linear: div(sum.linear),
            angular: div(sum.angular),
        };
        for &(j, back) in &self.cycle {
            self.welds[j as usize].add(mean, !back);
        }
    }

    pub(crate) fn finish(
        &mut self,
        world: &mut World,
        clusters: &Clusters,
        centres: &[Vec3],
        inv_dt: Fixed,
    ) {
        for &m in clusters.members.iter().rev() {
            let edge = self.branch[m as usize];
            if edge.joint != NONE {
                let w = self.parts[m as usize];
                self.parts[edge.parent as usize].add(w, false);
                self.welds[edge.joint as usize].add(w, m < edge.parent);
            }
        }
        let count = self.chords.len();
        for sweep in 0..16 {
            for i in 0..count {
                let k = if sweep % 2 == 0 { i } else { count - 1 - i };
                self.share(self.chords[k]);
            }
        }
        for &(a, b, index) in &clusters.links {
            if a >= b {
                continue;
            }
            let generation = world.joints.generation_at(index);
            let Some(joint) = world.joints.at_mut(index) else {
                continue;
            };
            if joint.break_force <= Fixed::ZERO && joint.break_torque <= Fixed::ZERO {
                continue;
            }
            let Some(part) = world.bodies.at(a) else {
                continue;
            };
            let frame = if joint.body_a.index() == a {
                joint.frame_a
            } else {
                joint.frame_b
            };
            let start =
                part.transform().apply(frame.translation) - centres[part.solver_index as usize];
            let end = self.poses[a as usize].apply(frame.translation);
            let arm = (start + end) * Fixed::HALF;
            let w = self.welds[index as usize];
            joint.applied_force = length(w.linear) * inv_dt;
            joint.applied_torque = length(w.angular - arm.cross(w.linear)) * inv_dt;
            if (joint.break_force > Fixed::ZERO && joint.applied_force > joint.break_force)
                || (joint.break_torque > Fixed::ZERO && joint.applied_torque > joint.break_torque)
            {
                joint.broken = true;
                world
                    .joint_breaks
                    .push(JointHandle::from_parts(index, generation));
            }
        }
    }
}
