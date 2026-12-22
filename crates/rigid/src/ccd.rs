//! Continuous collision: sweeping fast bodies to their first time of impact.
//!
//! Each sweep is made in the frame of the body swept against: the mover travels by its
//! own motion over the step minus the other body's, starting from where both began the
//! step. A mover that would have passed through is left where it first touches and is
//! then carried along with the other body for the rest of the step, so it ends the step
//! touching the other body's final position on the side it came from. Rotation during
//! the step is not swept.

use crate::Aabb;
use crate::body::BodyKind;
use crate::cluster::{Clusters, NONE};
use crate::handle::BodyHandle;
use crate::math::length;
use crate::narrow::{self, NarrowScratch};
use crate::query::{SWEEP_SKIN, sweep_shapes};
use crate::step::StepScratch;
use crate::world::World;
use renew_fixed::{Fixed, Transform3, Vec3};

/// The largest component of `v`, in size.
fn widest_axis(v: Vec3) -> Fixed {
    v.x.abs().max(v.y.abs()).max(v.z.abs())
}

impl World {
    /// How far body `index` moved its centre of mass during the step that is ending:
    /// the recorded travel of an awake dynamic body, the driven travel of a kinematic
    /// one, zero for anything else. `starts` lists body index and starting centre of
    /// mass in ascending index order.
    fn step_travel(&self, starts: &[(u32, Vec3)], index: u32, dt: Fixed) -> Vec3 {
        match self.bodies.at(index) {
            Some(body) if body.kind == BodyKind::Dynamic => starts
                .binary_search_by_key(&index, |entry| entry.0)
                .map_or(Vec3::ZERO, |slot| body.com - starts[slot].1),
            Some(body) if body.kind == BodyKind::Kinematic && body.is_active() => body.lin_vel * dt,
            _ => Vec3::ZERO,
        }
    }

    /// The two largest per-axis travels of any body this step, with the index of the
    /// body that made the largest.
    fn widest_travels(&self, starts: &[(u32, Vec3)], dt: Fixed) -> (Fixed, u32, Fixed) {
        let (mut top, mut top_index, mut second) = (Fixed::ZERO, u32::MAX, Fixed::ZERO);
        for (index, _, body) in self.bodies.iter() {
            if body.kind == BodyKind::Static {
                continue;
            }
            let moved = widest_axis(self.step_travel(starts, index, dt));
            if moved > top {
                second = top;
                top = moved;
                top_index = index;
            } else if moved > second {
                second = moved;
            }
        }
        (top, top_index, second)
    }

    /// Continuous collision: pulls bodies flagged for it back to their first time of impact.
    pub(crate) fn sweep_fast_bodies(&mut self, s: &mut StepScratch, dt: Fixed) {
        // Found the first time a flagged body needs it.
        let mut widest: Option<(Fixed, u32, Fixed)> = None;
        for i in 0..s.solver.start_poses.len() {
            let (index, start_com) = s.solver.start_poses[i];
            let Some(body) = self.bodies.at(index) else {
                continue;
            };
            if !body.ccd || body.sleeping {
                continue;
            }
            let travel = body.com - start_com;
            let distance = length(travel);
            let mut thin = Fixed::MAX;
            for c in &body.colliders {
                if let Some(col) = self.colliders.get(c.index(), c.generation()) {
                    if !col.sensor {
                        thin = thin.min(col.shape.inner_radius());
                    }
                }
            }
            if thin == Fixed::MAX {
                continue;
            }
            // How far anything else can have come toward this body, per axis.
            let (top, top_index, second) =
                *widest.get_or_insert_with(|| self.widest_travels(&s.solver.start_poses, dt));
            let reach = if top_index == index { second } else { top };
            // Only a body that moved further than its thinnest collider this step, or that
            // something else approached that fast, can have tunnelled. Twice the per-axis
            // figure is at least its length.
            if distance + reach + reach <= thin {
                continue;
            }
            let handle = BodyHandle::from_parts(index, self.bodies.generation_at(index));
            // Fraction of the motion, the collider that stopped it, and what it adds afterwards.
            let mut first: Option<(Fixed, u32, Vec3)> = None;
            for c in &body.colliders {
                let Some(col) = self.colliders.get(c.index(), c.generation()) else {
                    continue;
                };
                if col.sensor || !col.shape.is_convex() {
                    continue;
                }
                let start = Transform3::new(col.pose.translation - travel, col.pose.rotation);
                let found = self.sweep_collider(
                    c.index(),
                    &start,
                    travel,
                    handle,
                    reach,
                    &s.solver.start_poses,
                    &s.solver.clusters,
                    dt,
                    &mut s.narrow,
                );
                if let Some((t, other, carry)) = found {
                    if first.is_none_or(|(ft, fo, _)| t < ft || (t == ft && other < fo)) {
                        first = Some((t, other, carry));
                    }
                }
            }
            if let Some((t, _, carry)) = first {
                if t < Fixed::ONE {
                    // Translation only: the correction must be shared by
                    // every member or the sweep itself would open a weld.
                    let shift = start_com + travel * t + carry - body.com;
                    let clusters = &s.solver.clusters;
                    let cluster = clusters.cluster[index as usize];
                    let members = if cluster == NONE {
                        core::slice::from_ref(&index)
                    } else {
                        let (lo, hi) = clusters.ranges[cluster as usize];
                        &clusters.members[lo as usize..hi as usize]
                    };
                    for &part in members {
                        let generation = self.bodies.generation_at(part);
                        if let Some(part_body) = self.bodies.at_mut(part) {
                            part_body.com += shift;
                            part_body.sync_origin();
                        }
                        self.refresh_colliders(BodyHandle::from_parts(part, generation));
                    }
                }
            }
        }
    }

    /// Sweeps collider `collider_index` from `start` by `travel` against every solid
    /// collider of another body it may collide with, each in that body's own frame
    /// (`starts` and `dt` give the other bodies' motion over the step, `reach` the most
    /// any of them moved along one axis). Returns the smallest fraction of the motion at
    /// which it first touches something (ties go to the lower collider index), that
    /// collider's index, and the displacement that body goes on to make in the rest of the
    /// step. `None` if it reaches the end without touching anything. Things it already
    /// touches at the start are left to the contact solver.
    pub(crate) fn sweep_collider(
        &self,
        collider_index: u32,
        start: &Transform3,
        travel: Vec3,
        ignore: BodyHandle,
        reach: Fixed,
        starts: &[(u32, Vec3)],
        clusters: &Clusters,
        dt: Fixed,
        scratch: &mut NarrowScratch,
    ) -> Option<(Fixed, u32, Vec3)> {
        let mover = self.colliders.at(collider_index)?;
        let swept = narrow::swept_aabb(&mover.shape, start, travel)
            .expanded(SWEEP_SKIN * Fixed::from_int(8));
        let mut first: Option<(Fixed, u32, Vec3)> = None;
        // Colliders are found at where they ended the step; widen the search by how far
        // one can have come from.
        self.colliders_in_aabb(&swept.expanded(reach.max(Fixed::ZERO)), |index, other| {
            let root = clusters.root[ignore.index() as usize];
            if other.body == ignore
                || (root != NONE && root == clusters.root[other.body.index() as usize])
                || other.sensor
                || !other.filter.eligible(mover.filter)
                || (other.group != 0 && other.group == mover.group)
            {
                return;
            }
            let jointed = self.joints.iter().any(|(_, _, j)| {
                !j.collide_connected
                    && !j.broken
                    && ((j.body_a == ignore && j.body_b == other.body)
                        || (j.body_b == ignore && j.body_a == other.body))
            });
            let pair = (
                ignore.index().min(other.body.index()),
                ignore.index().max(other.body.index()),
            );
            if jointed || self.ignored_pairs.binary_search(&pair).is_ok() {
                return;
            }
            // Where the other collider began the step, and the box it has swept since.
            let other_travel = self.step_travel(starts, other.body.index(), dt);
            let other_start =
                Transform3::new(other.pose.translation - other_travel, other.pose.rotation);
            let other_swept = Aabb {
                min: other.aabb.min.component_min(other.aabb.min - other_travel),
                max: other.aabb.max.component_max(other.aabb.max - other_travel),
            };
            if !other_swept.overlaps(swept) {
                return;
            }
            let hit = sweep_shapes(
                &mover.shape,
                start,
                travel - other_travel,
                &other.shape,
                &other_start,
                true,
                scratch,
            );
            if let Some((t, _, _)) = hit {
                if first.is_none_or(|(ft, fi, _)| t < ft || (t == ft && index < fi)) {
                    first = Some((t, index, other_travel * (Fixed::ONE - t)));
                }
            }
        });
        first
    }
}
