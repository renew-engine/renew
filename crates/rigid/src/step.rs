//! One simulation tick: broadphase, pair upkeep, narrowphase, islands, sleep, continuous
//! collision and events. The solver itself lives in `solver.rs`.

use crate::Aabb;
use crate::body::{Body, BodyKind, POSITION_LIMIT, clamp_components};
use crate::collider::Collider;
use crate::contact::{
    ContactEvent, ContactPair, ContactPhase, ContactPoint, Manifold, TriggerEvent,
};
use crate::handle::BodyHandle;
use crate::math::{HiVec3, bits, length, rotation_between};
use crate::narrow::{self, NarrowScratch};
use crate::solver::SolverScratch;
use crate::world::{World, combine_materials};
use renew_fixed::{Fixed, Vec3};

/// Shortest step simulated, seconds (2⁻¹²): a smaller positive `dt` is raised to it.
const MIN_DT: Fixed = Fixed::from_bits(16);
/// Longest step simulated, seconds: a larger `dt` is cut to it.
const MAX_DT: Fixed = Fixed::ONE;
/// Shortest substep, in raw units of `Fixed`; the substep count is lowered to keep it.
pub(crate) const MIN_SUBSTEP_BITS: i64 = 4;
/// Smallest contact tolerance, metres (about a quarter of a millimetre).
const MIN_TOLERANCE: Fixed = Fixed::from_bits(16);

/// One moving collider's grown bounds, laid out for the sweep.
#[derive(Clone, Copy, Debug)]
struct SapEntry {
    min: [Fixed; 3],
    max: [Fixed; 3],
    index: u32,
}

impl SapEntry {
    fn new(index: u32, b: &Aabb) -> Self {
        Self {
            min: [b.min.x, b.min.y, b.min.z],
            max: [b.max.x, b.max.y, b.max.z],
            index,
        }
    }

    fn aabb(&self) -> Aabb {
        Aabb {
            min: Vec3::new(self.min[0], self.min[1], self.min[2]),
            max: Vec3::new(self.max[0], self.max[1], self.max[2]),
        }
    }

    /// Whether the boxes overlap on the two axes the sweep did not sort by.
    fn overlaps_across(&self, other: &Self, axis: usize) -> bool {
        let (b, c) = ((axis + 1) % 3, (axis + 2) % 3);
        self.min[b] <= other.max[b]
            && other.min[b] <= self.max[b]
            && self.min[c] <= other.max[c]
            && other.min[c] <= self.max[c]
    }
}

/// What the step needs to know about how a body is moving.
#[derive(Clone, Copy, Debug)]
struct Mover {
    com: Vec3,
    lin: Vec3,
    ang: Vec3,
}

impl Mover {
    /// The body's motion; a body that is asleep or static counts as still.
    fn of(body: &Body) -> Self {
        if body.is_active() {
            Self {
                com: body.com,
                lin: body.lin_vel,
                ang: body.ang_vel,
            }
        } else {
            Self {
                com: body.com,
                lin: Vec3::ZERO,
                ang: Vec3::ZERO,
            }
        }
    }

    fn velocity_at(&self, point: Vec3) -> Vec3 {
        self.lin + self.ang.cross(point - self.com)
    }

    /// A bound on how far any point of `collider` travels in `dt` because the body turns.
    fn turn_travel(&self, collider: &Collider, dt: Fixed) -> Fixed {
        if self.ang == Vec3::ZERO {
            return Fixed::ZERO;
        }
        let arm = length(collider.pose.translation - self.com) + collider.shape.bounding_radius();
        length(self.ang) * dt * arm
    }
}

/// The axis along which the centres of the boxes are most spread out (largest variance;
/// the lowest axis wins a tie). Integer arithmetic only, so the choice is the same everywhere.
fn sweep_axis(lists: [&[SapEntry]; 2]) -> usize {
    let centre = |e: &SapEntry, k: usize| bits(e.min[k]) + bits(e.max[k]);
    let mut lo = [i128::MAX; 3];
    let mut hi = [i128::MIN; 3];
    let mut count = 0i128;
    for e in lists.iter().flat_map(|l| l.iter()) {
        count += 1;
        for k in 0..3 {
            let c = centre(e, k);
            lo[k] = lo[k].min(c);
            hi[k] = hi[k].max(c);
        }
    }
    if count < 2 {
        return 0;
    }
    // Bring the widest extent down to 30 bits so the sums below cannot overflow.
    let widest = (0..3).map(|k| hi[k] - lo[k]).max().unwrap_or(0);
    let shift = (128 - widest.leading_zeros()).saturating_sub(30);
    let mut sum = [0i128; 3];
    let mut squares = [0i128; 3];
    for e in lists.iter().flat_map(|l| l.iter()) {
        for k in 0..3 {
            let d = (centre(e, k) - lo[k]) >> shift;
            sum[k] += d;
            squares[k] += d * d;
        }
    }
    let mut best = 0;
    let mut best_spread = i128::MIN;
    for k in 0..3 {
        let spread = count * squares[k] - sum[k] * sum[k];
        if spread > best_spread {
            best = k;
            best_spread = spread;
        }
    }
    best
}

/// Working memory reused from step to step. Holds no state: cloning a world leaves it empty.
#[derive(Debug, Default)]
pub(crate) struct StepScratch {
    /// Moving colliders whose body is in motion or was edited, sorted along the sweep axis.
    live: Vec<SapEntry>,
    /// The other moving colliders: asleep or parked, and untouched since the last step.
    dormant: Vec<SapEntry>,
    keys: Vec<(u32, u32)>,
    no_collide: Vec<(u32, u32)>,
    pair_buf: Vec<ContactPair>,
    manifolds: Vec<Manifold>,
    parent: Vec<u32>,
    island_awake: Vec<bool>,
    /// Islands touched by, or jointed to, a kinematic body that is moving this step.
    island_driven: Vec<bool>,
    island_rest: Vec<Fixed>,
    /// Bodies that left the supported range of positions this step.
    far: Vec<u32>,
    pub(crate) narrow: NarrowScratch,
    pub(crate) solver: SolverScratch,
}

impl Clone for StepScratch {
    fn clone(&self) -> Self {
        Self::default()
    }
}

fn find(parent: &mut [u32], mut i: u32) -> u32 {
    while parent[i as usize] != i {
        let up = parent[parent[i as usize] as usize];
        parent[i as usize] = up;
        i = up;
    }
    i
}

fn union(parent: &mut [u32], a: u32, b: u32) {
    let (ra, rb) = (find(parent, a), find(parent, b));
    if ra != rb {
        // The lower index becomes the root, so the island's identity does not depend on visit order.
        let (lo, hi) = (ra.min(rb), ra.max(rb));
        parent[hi as usize] = lo;
    }
}

/// Where a contact event sorts among the events of its pair.
fn phase_rank(phase: ContactPhase) -> u8 {
    match phase {
        ContactPhase::End => 0,
        ContactPhase::Begin => 1,
        ContactPhase::Persist => 2,
    }
}

impl World {
    /// Advances the simulation by `dt` seconds (one fixed tick, e.g. 1/60).
    ///
    /// Events of the previous step are replaced.
    ///
    /// Never panics and always does a bounded amount of work, whatever `dt` and the
    /// configuration hold:
    /// - a `dt` that is zero or negative does nothing at all (no tick, events kept);
    /// - a positive `dt` below 2⁻¹² s is raised to that, one above 1 s is cut to 1 s;
    /// - the configuration is used as [`crate::WorldConfig::sanitized`] returns it, and the
    ///   substep count is lowered where needed so that a substep is at least four raw
    ///   units of `Fixed` (about 61 µs) long;
    /// - a body that reaches ±2²⁴ m on an axis is held at that bound.
    pub fn step(&mut self, dt: Fixed) {
        if dt <= Fixed::ZERO {
            return;
        }
        let dt = dt.max(MIN_DT).min(MAX_DT);
        let written = self.config;
        self.config = written.sanitized();
        let longest = u32::try_from(dt.to_bits() / MIN_SUBSTEP_BITS).unwrap_or(u32::MAX);
        self.config.substeps = self.config.substeps.min(longest).max(1);

        self.contact_events.clear();
        self.trigger_events.clear();
        self.joint_breaks.clear();
        self.contact_events.append(&mut self.pending_contact_events);
        self.trigger_events.append(&mut self.pending_trigger_events);
        // An edited static body can now overlap things that are asleep: look at all of them.
        let statics_changed = self.static_dirty
            || self
                .bodies
                .iter()
                .any(|(_, _, b)| b.edited && b.kind == BodyKind::Static);
        self.rebuild_lists();
        let mut s = core::mem::take(&mut self.scratch);

        self.drive_kinematics(dt);
        self.broadphase(&mut s, dt, statics_changed);
        self.update_pairs(&mut s);
        self.narrowphase(&mut s, dt);
        self.build_islands(&mut s);
        self.solve(&mut s.solver, dt);
        self.update_sleep(&mut s, dt);
        self.sweep_fast_bodies(&mut s, dt);
        self.emit_events();
        self.index_body_pairs();

        s.far.clear();
        for (index, _, body) in self.bodies.iter_mut() {
            body.force = Vec3::ZERO;
            body.torque = Vec3::ZERO;
            body.edited = false;
            if clamp_components(body.position, POSITION_LIMIT) != body.position {
                s.far.push(index);
            }
        }
        for &index in &s.far {
            let generation = self.bodies.generation_at(index);
            if let Some(body) = self.bodies.at_mut(index) {
                body.position = clamp_components(body.position, POSITION_LIMIT);
                body.sync_com();
            }
            self.refresh_colliders(BodyHandle::from_parts(index, generation));
        }
        self.scratch = s;
        self.config = written;
        self.tick += 1;
    }

    /// Turns kinematic targets into the velocities that reach them this step.
    fn drive_kinematics(&mut self, dt: Fixed) {
        let inv_dt = crate::math::div(Fixed::ONE, dt);
        for (_, _, body) in self.bodies.iter_mut() {
            if body.kind != BodyKind::Kinematic {
                continue;
            }
            if let Some(target) = body.kinematic_target {
                let target_com = target.translation + target.rotation.rotate(body.local_com);
                body.lin_vel = (target_com - body.com) * inv_dt;
                body.ang_vel = rotation_between(body.rotation, target.rotation) * inv_dt;
            }
        }
    }

    fn may_collide(&self, ia: u32, ib: u32, no_collide: &[(u32, u32)]) -> bool {
        let (Some(a), Some(b)) = (self.colliders.at(ia), self.colliders.at(ib)) else {
            return false;
        };
        if a.body == b.body || !a.filter.eligible(b.filter) || (a.group != 0 && a.group == b.group)
        {
            return false;
        }
        let kind = |h: BodyHandle| {
            self.bodies
                .at(h.index())
                .map_or(BodyKind::Static, |x| x.kind)
        };
        let sensor = a.sensor || b.sensor;
        if !sensor {
            if kind(a.body) != BodyKind::Dynamic && kind(b.body) != BodyKind::Dynamic {
                return false;
            }
            let key = (
                a.body.index().min(b.body.index()),
                a.body.index().max(b.body.index()),
            );
            if no_collide.binary_search(&key).is_ok() {
                return false;
            }
        }
        true
    }

    /// Finds the pairs of colliders whose grown bounds overlap, as sorted index pairs.
    ///
    /// Every moving collider's box is grown by the speculative margin and, if its body is
    /// in motion, swept along the body's travel over the step (capped, see
    /// `WorldConfig::max_speculative_travel`), so a fast body meets what it is about to hit.
    ///
    /// Only pairs with at least one *live* collider are looked for: one whose body is in
    /// motion or was edited since the last step. Two colliders that are both dormant cannot
    /// have started or stopped overlapping, so their pairs are simply kept (`update_pairs`)
    /// and a sleeping pile costs nothing here. The sweep runs along whichever axis the
    /// boxes are most spread out on, and candidates are checked on the other two axes
    /// before anything else is looked up.
    fn broadphase(&mut self, s: &mut StepScratch, dt: Fixed, statics_changed: bool) {
        let margin = self.config.speculative_margin;
        let limit = self.config.max_speculative_travel;
        s.live.clear();
        s.dormant.clear();
        s.keys.clear();
        for &index in &self.moving_list {
            let Some(c) = self.colliders.at(index) else {
                continue;
            };
            let Some(body) = self.bodies.at(c.body.index()) else {
                continue;
            };
            let mut fat = c.aabb.expanded(margin);
            let active = body.is_active();
            if active {
                let mover = Mover::of(body);
                let sweep = (mover.lin * dt).clamp_length(limit);
                let turn = Vec3::splat(mover.turn_travel(c, dt).min(limit));
                fat.min = fat.min + sweep.component_min(Vec3::ZERO) - turn;
                fat.max = fat.max + sweep.component_max(Vec3::ZERO) + turn;
            }
            let entry = SapEntry::new(index, &fat);
            if active || body.edited {
                s.live.push(entry);
            } else {
                s.dormant.push(entry);
            }
            if let Some(c) = self.colliders.at_mut(index) {
                c.fat = fat;
            }
        }
        if s.live.is_empty() && !statics_changed {
            return;
        }
        s.no_collide.clear();
        for (_, _, joint) in self.joints.iter() {
            if !joint.collide_connected && !joint.broken {
                let (a, b) = (joint.body_a.index(), joint.body_b.index());
                s.no_collide.push((a.min(b), a.max(b)));
            }
        }
        s.no_collide.extend_from_slice(&self.ignored_pairs);
        s.no_collide.sort_unstable();

        let axis = sweep_axis([&s.live, &s.dormant]);
        s.live.sort_unstable_by_key(|e| (e.min[axis], e.index));
        s.dormant.sort_unstable_by_key(|e| (e.min[axis], e.index));
        let StepScratch {
            live,
            dormant,
            keys,
            no_collide,
            ..
        } = s;
        let mut tests = 0u64;
        let mut candidate = |a: &SapEntry, b: &SapEntry, tests: &mut u64| {
            *tests += 1;
            if a.overlaps_across(b, axis) && self.may_collide(a.index, b.index, no_collide) {
                keys.push((a.index.min(b.index), a.index.max(b.index)));
            }
        };
        // Live against live: the classic sweep.
        for (i, a) in live.iter().enumerate() {
            for b in &live[i + 1..] {
                if b.min[axis] > a.max[axis] {
                    break;
                }
                candidate(a, b, &mut tests);
            }
        }
        // Live against dormant: walk both sorted lists together; whichever box starts first
        // scans forward through the other list, so each overlapping pair is seen once.
        let (mut li, mut di) = (0, 0);
        while li < live.len() && di < dormant.len() {
            if live[li].min[axis] <= dormant[di].min[axis] {
                let a = &live[li];
                for b in &dormant[di..] {
                    if b.min[axis] > a.max[axis] {
                        break;
                    }
                    candidate(a, b, &mut tests);
                }
                li += 1;
            } else {
                let b = &dormant[di];
                for a in &live[li..] {
                    if a.min[axis] > b.max[axis] {
                        break;
                    }
                    candidate(a, b, &mut tests);
                }
                di += 1;
            }
        }
        // Against the static tree: live colliders always, the dormant ones only when a
        // static collider changed under them.
        let dormant_too: &[SapEntry] = if statics_changed { dormant } else { &[] };
        for entry in live.iter().chain(dormant_too) {
            let fat = entry.aabb();
            self.static_tree.query(&fat, |item| {
                let other = self.static_list[item as usize];
                let overlaps = self
                    .colliders
                    .at(other)
                    .is_some_and(|c| c.aabb.overlaps(fat));
                if overlaps && self.may_collide(entry.index, other, no_collide) {
                    keys.push((entry.index.min(other), entry.index.max(other)));
                }
            });
        }
        keys.sort_unstable();
        keys.dedup();
        self.broadphase_tests = self.broadphase_tests.wrapping_add(tests);
    }

    fn wake_index(&mut self, body: BodyHandle) {
        if let Some(b) = self.bodies.at_mut(body.index()) {
            b.sleeping = false;
            b.sleep_time = Fixed::ZERO;
        }
    }

    /// Whether neither body of the pair is in motion or was edited since the last step:
    /// the broadphase did not look at such a pair, and nothing about it can have changed.
    fn pair_is_dormant(&self, pair: &ContactPair) -> bool {
        let still = |h: BodyHandle| {
            self.bodies
                .get(h.index(), h.generation())
                .is_some_and(|b| !b.is_active() && !b.edited)
        };
        still(pair.body_a) && still(pair.body_b)
    }

    /// Reconciles the persistent pair list with this step's overlaps.
    fn update_pairs(&mut self, s: &mut StepScratch) {
        s.pair_buf.clear();
        let mut old = core::mem::take(&mut self.pairs);
        let mut next_key = 0usize;
        for pair in old.drain(..) {
            let key = pair.key();
            while next_key < s.keys.len() && s.keys[next_key] < key {
                let fresh = self.new_pair(s.keys[next_key]);
                s.pair_buf.push(fresh);
                next_key += 1;
            }
            if next_key < s.keys.len() && s.keys[next_key] == key {
                s.pair_buf.push(pair);
                next_key += 1;
            } else if self.pair_is_dormant(&pair) {
                s.pair_buf.push(pair);
            } else {
                self.end_pair(pair);
            }
        }
        while next_key < s.keys.len() {
            let fresh = self.new_pair(s.keys[next_key]);
            s.pair_buf.push(fresh);
            next_key += 1;
        }
        core::mem::swap(&mut old, &mut s.pair_buf);
        self.pairs = old;
    }

    fn new_pair(&mut self, key: (u32, u32)) -> ContactPair {
        let collider_a = self.collider_handle(key.0);
        let collider_b = self.collider_handle(key.1);
        let (mut body_a, mut body_b) = (BodyHandle::INVALID, BodyHandle::INVALID);
        let mut sensor = false;
        let mut combined = (Fixed::ZERO, Fixed::ZERO, Fixed::ZERO, Fixed::ZERO);
        if let (Some(a), Some(b)) = (self.colliders.at(key.0), self.colliders.at(key.1)) {
            body_a = a.body;
            body_b = b.body;
            sensor = a.sensor || b.sensor;
            combined = combine_materials(&a.material, &b.material);
        }
        ContactPair {
            collider_a,
            collider_b,
            body_a,
            body_b,
            manifolds: self.manifold_pool.pop().unwrap_or_default(),
            touching: false,
            contact: false,
            engaged: false,
            sensor,
            friction: combined.0,
            restitution: combined.1,
            rolling: combined.2,
            spinning: combined.3,
            step_impulse: Fixed::ZERO,
            step_approach: Fixed::ZERO,
            began: false,
            fresh: false,
        }
    }

    /// Retires a pair whose bounds no longer overlap.
    fn end_pair(&mut self, pair: ContactPair) {
        if pair.contact {
            self.push_end_events(&pair);
            self.wake_index(pair.body_a);
            self.wake_index(pair.body_b);
        }
        let mut list = pair.manifolds;
        list.clear();
        self.manifold_pool.push(list);
    }

    pub(crate) fn push_end_events(&mut self, pair: &ContactPair) {
        if pair.sensor {
            self.push_trigger(pair, false);
        } else {
            self.contact_events.push(ContactEvent {
                phase: ContactPhase::End,
                collider_a: pair.collider_a,
                collider_b: pair.collider_b,
                body_a: pair.body_a,
                body_b: pair.body_b,
                point: Vec3::ZERO,
                normal: Vec3::ZERO,
                impulse: Fixed::ZERO,
                approach_speed: Fixed::ZERO,
            });
        }
    }

    fn push_trigger(&mut self, pair: &ContactPair, entered: bool) {
        let a_sensor = self
            .colliders
            .at(pair.collider_a.index())
            .is_some_and(|c| c.sensor);
        let b_sensor = self
            .colliders
            .at(pair.collider_b.index())
            .is_some_and(|c| c.sensor);
        if a_sensor {
            self.trigger_events.push(TriggerEvent {
                entered,
                sensor: pair.collider_a,
                other: pair.collider_b,
                sensor_body: pair.body_a,
                other_body: pair.body_b,
            });
        }
        if b_sensor {
            self.trigger_events.push(TriggerEvent {
                entered,
                sensor: pair.collider_b,
                other: pair.collider_a,
                sensor_body: pair.body_b,
                other_body: pair.body_a,
            });
        }
    }

    /// Refreshes the manifolds of every pair that has a body in motion or edited since the
    /// last step, carrying impulses over.
    ///
    /// Contact points are asked for up to the speculative margin plus the distance the two
    /// bodies can close during the step, so a body arriving fast gets its contact row while
    /// it is still short of the surface and is stopped there, not found beyond it one step
    /// later. Having points does not make a pair *touching*: that takes a point within the
    /// contact tolerance (see [`ContactPair::is_touching`]).
    fn narrowphase(&mut self, s: &mut StepScratch, dt: Fixed) {
        let base = self.config.speculative_margin;
        let limit = self.config.max_speculative_travel;
        let slop = self.config.linear_slop;
        let match_radius_sq = Fixed::from_ratio(4, 10_000);
        let mut tests = 0u64;
        for i in 0..self.pairs.len() {
            {
                let pair = &mut self.pairs[i];
                pair.fresh = false;
                pair.began = false;
                pair.step_impulse = Fixed::ZERO;
                pair.step_approach = Fixed::ZERO;
            }
            let (ha, hb) = (self.pairs[i].body_a, self.pairs[i].body_b);
            let (Some(ba), Some(bb)) = (self.bodies.at(ha.index()), self.bodies.at(hb.index()))
            else {
                continue;
            };
            if !ba.is_active() && !bb.is_active() && !ba.edited && !bb.edited {
                continue;
            }
            let (com_a, rot_a) = (ba.com, ba.rotation.to_mat3());
            let (ma, mb) = (Mover::of(ba), Mover::of(bb));
            let (ia, ib) = (
                self.pairs[i].collider_a.index(),
                self.pairs[i].collider_b.index(),
            );
            let (Some(ca), Some(cb)) = (self.colliders.at(ia), self.colliders.at(ib)) else {
                continue;
            };
            // How far the two can close in this step, whatever the direction of contact.
            let relative = mb.lin - ma.lin;
            let mut closing = ma.turn_travel(ca, dt) + mb.turn_travel(cb, dt);
            if relative != Vec3::ZERO {
                closing += length(relative * dt);
            }
            let thickness = match (ca.shape.is_convex(), cb.shape.is_convex()) {
                (true, true) => ca.shape.inner_radius().min(cb.shape.inner_radius()),
                (true, false) => ca.shape.inner_radius(),
                (false, _) => cb.shape.inner_radius(),
            };
            // Surfaces count as meeting within the slop, or half the thinner shape's
            // thickness where that is less: a grain is not touching from body lengths away.
            let tolerance = slop.min(thickness * Fixed::HALF).max(MIN_TOLERANCE);
            let margin = base + closing.min(limit);
            tests += 1;
            s.manifolds.clear();
            // Whether the pair was in contact last step (its manifolds are still last step's).
            let held = self.pairs[i].manifolds.iter().any(|m| m.count > 0);
            narrow::collide(
                &ca.shape,
                &ca.pose,
                &cb.shape,
                &cb.pose,
                margin,
                held,
                &mut s.narrow,
                &mut s.manifolds,
            );
            // Points found only thanks to the reach a fast pair is given must be met within
            // the step: a body passing an edge or corner within that reach would otherwise be
            // stopped on the extended plane of the face beside it (a ghost contact).
            // A turn is not swept: a pair turning by more than a quarter of the plain margin
            // in the step keeps its points.
            let turning = ma.turn_travel(ca, dt) + mb.turn_travel(cb, dt);
            let ahead_only = !held
                && margin > base
                && turning <= base * Fixed::from_ratio(1, 4)
                && s.manifolds
                    .iter()
                    .all(|m| m.points().iter().all(|p| p.separation > base));
            if ahead_only && !s.manifolds.is_empty() {
                // The relative travel of A against B over the step, its velocity and what its
                // acceleration (gravity and applied forces) adds, with a quarter more to spare.
                let gravity = self.config.gravity;
                let accel = |b: &Body| {
                    if b.kind == BodyKind::Dynamic && b.is_active() {
                        let m = b.inv_mass;
                        gravity * b.gravity_scale + HiVec3 { x: m, y: m, z: m }.mul_vec(b.force)
                    } else {
                        Vec3::ZERO
                    }
                };
                let pace = (ma.lin - mb.lin) + (accel(ba) - accel(bb)) * (dt * Fixed::HALF);
                let travel = pace * (dt + dt * Fixed::from_ratio(1, 4));
                let met = if ca.shape.is_convex() {
                    crate::query::sweep_shapes(
                        &ca.shape,
                        &ca.pose,
                        travel,
                        &cb.shape,
                        &cb.pose,
                        false,
                        &mut s.narrow,
                    )
                } else {
                    crate::query::sweep_shapes(
                        &cb.shape,
                        &cb.pose,
                        -travel,
                        &ca.shape,
                        &ca.pose,
                        false,
                        &mut s.narrow,
                    )
                };
                if met.is_none() {
                    s.manifolds.clear();
                }
            }
            let pair = &mut self.pairs[i];
            let was = pair.contact;
            let (near, contact, engaged);
            if pair.sensor {
                contact = s
                    .manifolds
                    .iter()
                    .any(|m| m.points().iter().any(|p| p.separation <= Fixed::ZERO));
                near = contact;
                engaged = false;
            } else {
                near = s.manifolds.iter().any(|m| m.count > 0);
                // Once touching, a pair stays so until the gap is twice the tolerance.
                let within = if was {
                    tolerance + tolerance
                } else {
                    tolerance
                };
                let mut meets = false;
                let mut closes = false;
                for m in &s.manifolds {
                    for p in m.points() {
                        if p.separation <= within {
                            meets = true;
                        } else if !closes {
                            let approach = (mb.velocity_at(p.point) - ma.velocity_at(p.point))
                                .dot(m.normal)
                                .min(Fixed::ZERO);
                            closes = p.separation + approach * dt <= tolerance;
                        }
                    }
                }
                contact = meets;
                engaged = meets || closes;
                for m in &mut s.manifolds {
                    // The same part of a mesh if it is still there, else whatever pushed the same way.
                    let old = pair.manifolds.iter().find(|o| o.sub == m.sub).or_else(|| {
                        pair.manifolds
                            .iter()
                            .find(|o| o.normal.dot(m.normal) > Fixed::from_ratio(99, 100))
                    });
                    for k in 0..m.count as usize {
                        let p = &mut m.points[k];
                        p.local_a = rot_a.transpose_mul_vec(p.point - com_a);
                        let Some(old) = old else { continue };
                        let mut carried = old.points().iter().find(|q| q.feature == p.feature);
                        if carried.is_none() {
                            carried = old.points().iter().find(|q| {
                                (q.local_a - p.local_a).length_squared() <= match_radius_sq
                            });
                        }
                        if let Some(q) = carried {
                            p.normal_impulse = q.normal_impulse;
                        }
                    }
                    if let Some(old) = old {
                        if old.normal.dot(m.normal) > Fixed::from_ratio(9, 10) {
                            m.tangent_impulse = old.tangent_impulse;
                            m.twist_impulse = old.twist_impulse;
                            m.roll_impulse = old.roll_impulse;
                        }
                    }
                }
            }
            core::mem::swap(&mut pair.manifolds, &mut s.manifolds);
            pair.touching = near;
            pair.contact = contact;
            pair.engaged = engaged;
            pair.fresh = true;
            pair.began = contact && !was;
            if was != contact && (pair.sensor || !contact) {
                // Copy the pair's identity without its manifold list (no allocation).
                let manifolds = core::mem::take(&mut pair.manifolds);
                let snapshot = pair.clone();
                pair.manifolds = manifolds;
                if snapshot.sensor {
                    self.push_trigger(&snapshot, contact);
                } else {
                    self.push_end_events(&snapshot);
                    self.wake_index(ha);
                    self.wake_index(hb);
                }
            }
        }
        self.narrowphase_tests = self.narrowphase_tests.wrapping_add(tests);
    }

    /// Groups dynamic bodies joined by contacts and joints, and wakes every island with an awake member.
    fn build_islands(&mut self, s: &mut StepScratch) {
        let n = self.bodies.slot_count();
        s.parent.clear();
        s.parent.extend(0..u32::try_from(n).unwrap_or(u32::MAX));
        s.island_awake.clear();
        s.island_awake.resize(n, false);
        s.island_driven.clear();
        s.island_driven.resize(n, false);
        let dynamic = |w: &World, h: BodyHandle| {
            w.bodies
                .at(h.index())
                .is_some_and(|b| b.kind == BodyKind::Dynamic)
        };
        for pair in &self.pairs {
            if pair.engaged
                && !pair.sensor
                && dynamic(self, pair.body_a)
                && dynamic(self, pair.body_b)
            {
                union(&mut s.parent, pair.body_a.index(), pair.body_b.index());
            }
        }
        for (_, _, joint) in self.joints.iter() {
            if !joint.broken && dynamic(self, joint.body_a) && dynamic(self, joint.body_b) {
                union(&mut s.parent, joint.body_a.index(), joint.body_b.index());
            }
        }
        for (index, _, body) in self.bodies.iter() {
            if body.kind == BodyKind::Dynamic && !body.sleeping {
                let root = find(&mut s.parent, index);
                s.island_awake[root as usize] = true;
            }
        }
        // A moving kinematic body wakes whatever it touches or is jointed to, and a static
        // or parked kinematic body that was just edited (teleported in, say) wakes what it
        // now touches.
        let moving = |w: &World, h: BodyHandle| {
            w.bodies
                .at(h.index())
                .is_some_and(|b| b.kind == BodyKind::Kinematic && b.is_active())
        };
        let placed = |w: &World, h: BodyHandle| {
            w.bodies
                .at(h.index())
                .is_some_and(|b| b.kind != BodyKind::Dynamic && b.edited)
        };
        for pair in &self.pairs {
            if !pair.engaged || pair.sensor {
                continue;
            }
            for (mover, other) in [(pair.body_a, pair.body_b), (pair.body_b, pair.body_a)] {
                if !dynamic(self, other) {
                    continue;
                }
                if moving(self, mover) {
                    let root = find(&mut s.parent, other.index());
                    s.island_awake[root as usize] = true;
                    s.island_driven[root as usize] = true;
                } else if placed(self, mover) {
                    let root = find(&mut s.parent, other.index());
                    s.island_awake[root as usize] = true;
                }
            }
        }
        for (_, _, joint) in self.joints.iter() {
            for (mover, other) in [(joint.body_a, joint.body_b), (joint.body_b, joint.body_a)] {
                if !joint.broken && moving(self, mover) && dynamic(self, other) {
                    let root = find(&mut s.parent, other.index());
                    s.island_awake[root as usize] = true;
                    s.island_driven[root as usize] = true;
                }
            }
        }
        for (index, _, body) in self.bodies.iter_mut() {
            if body.kind == BodyKind::Dynamic && body.sleeping {
                let root = find(&mut s.parent, index);
                if s.island_awake[root as usize] {
                    body.sleeping = false;
                    body.sleep_time = Fixed::ZERO;
                }
            }
        }
    }

    /// Advances rest timers and puts whole islands to sleep once every member has rested long enough.
    fn update_sleep(&mut self, s: &mut StepScratch, dt: Fixed) {
        if !self.config.allow_sleep {
            return;
        }
        let n = self.bodies.slot_count();
        s.island_rest.clear();
        s.island_rest.resize(n, Fixed::MAX);
        let lin_sq = self.config.sleep_linear * self.config.sleep_linear;
        let ang_sq = self.config.sleep_angular * self.config.sleep_angular;
        for (index, _, body) in self.bodies.iter_mut() {
            if body.kind != BodyKind::Dynamic || body.sleeping {
                continue;
            }
            let resting = body.can_sleep
                && body.lin_vel.length_squared() <= lin_sq
                && body.ang_vel.length_squared() <= ang_sq
                && body.force == Vec3::ZERO
                && body.torque == Vec3::ZERO;
            body.sleep_time = if resting {
                body.sleep_time + dt
            } else {
                Fixed::ZERO
            };
            let root = find(&mut s.parent, index) as usize;
            s.island_rest[root] = s.island_rest[root].min(body.sleep_time);
        }
        // Anything touching or jointed to a kinematic body that moved this step stays awake.
        for (root, driven) in s.island_driven.iter().enumerate() {
            if *driven && root < n {
                s.island_rest[root] = Fixed::ZERO;
            }
        }
        // A joint may have held its load motionless for the entire step in
        // which it broke. Give the parts a free step before allowing sleep.
        for joint in self.joint_breaks.iter().filter_map(|&h| self.joint(h)) {
            for body in [joint.body_a, joint.body_b] {
                let root = find(&mut s.parent, body.index()) as usize;
                s.island_rest[root] = Fixed::ZERO;
            }
        }
        let limit = self.config.time_to_sleep;
        for (index, _, body) in self.bodies.iter_mut() {
            if body.kind != BodyKind::Dynamic || body.sleeping {
                continue;
            }
            let root = find(&mut s.parent, index) as usize;
            if s.island_rest[root] > Fixed::ZERO && s.island_rest[root] >= limit {
                body.sleeping = true;
                body.lin_vel = Vec3::ZERO;
                body.ang_vel = Vec3::ZERO;
            }
        }
    }

    /// Reports begin / persist events with the impulses the solver applied, in pair order.
    ///
    /// A pair the narrowphase saw only as near (speculative points, a gap) but which the
    /// solver had to push on has met during the step: it begins here, in the step that
    /// carries the impact's impulse and approach speed.
    fn emit_events(&mut self) {
        for i in 0..self.pairs.len() {
            let pair = &mut self.pairs[i];
            if pair.sensor || !pair.fresh {
                continue;
            }
            if !pair.contact && pair.touching && pair.step_impulse > Fixed::ZERO {
                pair.contact = true;
                pair.engaged = true;
                pair.began = true;
            }
            if !pair.contact {
                continue;
            }
            let began = pair.began;
            let mut deepest: Option<(&ContactPoint, Vec3)> = None;
            for m in &pair.manifolds {
                for p in m.points() {
                    if deepest.is_none_or(|(d, _)| p.separation < d.separation) {
                        deepest = Some((p, m.normal));
                    }
                }
            }
            let (point, normal) = deepest.map_or((Vec3::ZERO, Vec3::ZERO), |(p, n)| (p.point, n));
            let event = ContactEvent {
                phase: if began {
                    ContactPhase::Begin
                } else {
                    ContactPhase::Persist
                },
                collider_a: pair.collider_a,
                collider_b: pair.collider_b,
                body_a: pair.body_a,
                body_b: pair.body_b,
                point,
                normal,
                impulse: pair.step_impulse,
                approach_speed: pair.step_approach,
            };
            self.contact_events.push(event);
        }
        // The keys are unique within a step, so an in-place unstable sort gives one order
        // and, unlike a stable sort, never allocates.
        self.contact_events.sort_unstable_by_key(|e| {
            (
                e.collider_a.index(),
                e.collider_b.index(),
                e.collider_a.generation(),
                e.collider_b.generation(),
                phase_rank(e.phase),
            )
        });
        self.trigger_events.sort_unstable_by_key(|e| {
            (
                e.sensor.index().min(e.other.index()),
                e.sensor.index().max(e.other.index()),
                e.sensor.index(),
                e.sensor.generation(),
                e.other.generation(),
                e.entered,
            )
        });
    }
}
