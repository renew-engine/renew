//! The substepped soft-constraint solver: gathering bodies, contact rows and joint rows,
//! the solve and relax passes, and writing poses and velocities back.

use crate::body::{AxisLocks, BodyKind};
use crate::cluster::{Clusters, NONE};
use crate::direct::DirectFactor;
use crate::handle::{BodyHandle, JointHandle};
use crate::joint::{AxisMotion, Joint, JointBody, JointKind};
use crate::math::{HiVec3, length, tangents};
use crate::row::{AnchorError, Row, RowCtx, RowKind, Softness, SolverBody};
use crate::world::World;
use renew_fixed::{Fixed, Mat3, Quat, Transform3, Vec3};

/// Per-solver-body data the integrator needs and the rows do not.
#[derive(Clone, Copy, Debug)]
struct Motion {
    /// Velocity gained per substep from gravity and applied forces.
    dv: Vec3,
    /// Angular velocity gained per substep from applied torques.
    dw: Vec3,
    /// Fraction of linear velocity kept per substep after drag.
    lin_keep: Fixed,
    /// Fraction of angular velocity kept per substep after drag.
    ang_keep: Fixed,
    /// Orientation, advanced every substep (the 62-bit state rounded).
    rot: Quat,
    /// Orientation at 62 fractional bits: what is actually integrated.
    rot_fine: [i64; 4],
    /// Slot of the body this solver body mirrors (a cluster's root body).
    body: u32,
    /// The cluster this solver body stands for (see the cluster module), or `NONE`.
    cluster: u32,
    locks: AxisLocks,
    dynamic: bool,
}

/// One side of a joint as the solver sees it (see `World::joint_side`).
#[derive(Clone, Copy, Debug)]
struct JointSide {
    /// Centre of mass of the solver body, its orientation for the joint frame, and the
    /// centre of mass the joint builder measures the anchor from (in that orientation).
    com: Vec3,
    rot: Quat,
    local_com: Vec3,
    /// The anchor from the solver body's centre of mass, in the frame its orientation is
    /// integrated in, and in world axes.
    local: Vec3,
    arm: Vec3,
}

/// A cluster of welded bodies as one solver body: its state, motion, centre of mass in the
/// world and in its root body's frame.
#[derive(Clone, Copy, Debug)]
struct ClusterBody {
    state: SolverBody,
    motion: Motion,
    com: Vec3,
    local_com: Vec3,
}

/// Where one joint's rows are, and what is needed to re-measure its anchors each substep.
#[derive(Clone, Copy, Debug)]
struct JointRange {
    /// Slot of the joint.
    joint: u32,
    start: u32,
    end: u32,
    /// Solver slots of the two bodies.
    a: u32,
    b: u32,
    /// Each anchor relative to its body's centre of mass, in body axes.
    local_a: Vec3,
    local_b: Vec3,
    /// The same lever arms in world axes at the start of the step.
    arm_a: Vec3,
    arm_b: Vec3,
    /// Anchor B minus anchor A at the start of the step.
    gap: Vec3,
    /// Where along the gap every row of the joint acts (see `Joint::lever_share`), and
    /// whether the joint pins its anchors together.
    share: Fixed,
    pins: bool,
    /// How much of the gap the points the rows act at span now (see `lever_offsets` in the
    /// joint module), and the turn of the axes the anchor rows hold the gap along since the
    /// step began: the axes turn with the point the rows act at, at the share-weighted
    /// angular velocity of the two bodies times that span.
    span: Fixed,
    /// The anchor axes' turn at 62 fractional bits (see `math::integrate_fine`).
    frame: [i64; 4],
    /// The lever arms the rows push through now: from each centre of mass to that point.
    lever_a: Vec3,
    lever_b: Vec3,
    /// Whether any row pushes the bodies apart or together (has a linear part), and so
    /// acts through lever arms that turn with the bodies.
    levered: bool,
    /// Whether the joint has distance rows, whose direction swings with the bodies.
    radial: bool,
    /// Whether the joint has been re-measured this step (and so must keep being).
    refreshed: bool,
}

/// The rows of one manifold.
#[derive(Clone, Copy, Debug)]
struct ContactConstraint {
    /// A joint in the same component needs contact sweeps between joint passes.
    coupled: bool,
    pair: u32,
    manifold: u32,
    normal: [Row; 4],
    count: u8,
    tangent: [Row; 2],
    twist: Option<Row>,
    roll: Option<[Row; 2]>,
    friction: Fixed,
    /// Torsional friction limit per unit of normal impulse, metres.
    twist_arm: Fixed,
    /// Rolling resistance limit per unit of normal impulse, metres.
    roll_arm: Fixed,
    restitution: Fixed,
    /// Normal velocity of each point before the solve, for restitution.
    approach: [Fixed; 4],
    /// Points that started the step apart: their approach speed is taken in the substep
    /// in which they first push back, so it includes what gravity added on the way in.
    pending: [bool; 4],
    /// Largest normal impulse each point saw during the step.
    peak: [Fixed; 4],
    /// Sum of normal impulses over all substeps.
    total: Fixed,
}

// A high mass ratio can require many more substeps than the rest of the world.
// A light link needs to turn through a large angle to correct a tiny gap under
// tension. The drift limiter then takes too little of the correction to catch up.
// Shorter substeps reduce the drift at its source. Choose the rate per connected
// component so a heavy load cannot change an unrelated body's trajectory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Batch {
    #[default]
    Normal,
    Rope8,
    Rope16,
    Rope32,
    Stack,
    Settle,
}

#[derive(Clone, Copy, Debug, Default)]
struct Island {
    balls: u32,
    joint: bool,
    joint_rows: bool,
    limited: bool,
    support: bool,
    engaged: bool,
    driven: bool,
    moving: bool,
    short: bool,
    ratio: u32,
    batch: Batch,
}

impl Island {
    fn choose(self, sleep: bool) -> Batch {
        // Never retime a motor, a drive or a moving platform.
        if self.driven {
            return Batch::Normal;
        }
        // Empirical stability envelope at 60 Hz. A single ball joint
        // has no light intermediate link and needs no special treatment.
        if self.balls >= 2 && !self.limited {
            if self.ratio > 1024 {
                return Batch::Rope32;
            }
            if self.ratio > 256 {
                return Batch::Rope16;
            }
            if self.ratio > 24 || (self.short && self.balls >= 32) {
                return Batch::Rope8;
            }
        }
        if self.support && !self.joint && self.ratio > 16 {
            return Batch::Stack;
        }
        if sleep && self.limited && self.engaged && self.balls == 0 && !self.moving {
            return Batch::Settle;
        }
        Batch::Normal
    }
}

#[derive(Debug, Default)]
struct Schedule {
    parent: Vec<u32>,
    islands: Vec<Island>,
    batch: Vec<Batch>,
}

impl Schedule {
    /// These components include even speculative contacts. Unlike sleep islands,
    /// two components here must have no constraint at all between moving bodies.
    fn partition(&mut self, world: &World) -> u32 {
        let n = world.bodies.slot_count();
        if world.joints.len() == 0 && world.pairs.len() < 2 {
            self.batch.clear();
            self.batch.resize(n, Batch::Normal);
            return 1;
        }
        self.parent.clear();
        self.parent.extend(0..n as u32);
        self.islands.clear();
        self.islands.resize(n, Island::default());
        let dynamic = |i| {
            world
                .bodies
                .at(i)
                .is_some_and(|b| b.kind == BodyKind::Dynamic && !b.sleeping)
        };
        let mut connect = |a: u32, b: u32| {
            if dynamic(a) && dynamic(b) {
                let x = group_root(&mut self.parent, a);
                let y = group_root(&mut self.parent, b);
                self.parent[x.max(y) as usize] = x.min(y);
            }
        };
        for (_, _, j) in world.joints.iter().filter(|(_, _, j)| !j.broken) {
            connect(j.body_a.index(), j.body_b.index());
        }
        for p in world.pairs.iter().filter(|p| p.touching && !p.sensor) {
            connect(p.body_a.index(), p.body_b.index());
        }
        for i in 0..n {
            self.parent[i] = group_root(&mut self.parent, i as u32);
        }
        // The schedule depends only on the current state. Components use
        // their largest adjacent mass ratio, measured before any rounding
        // of a body's mass to the public 16 fractional bits.
        let mut edge = |a: u32, b: u32, joint: Option<&Joint>, engaged: bool| {
            if !dynamic(a) && !dynamic(b) {
                return;
            }
            let i = if dynamic(a) { a } else { b };
            let island = &mut self.islands[self.parent[i as usize] as usize];
            let (Some(ba), Some(bb)) = (world.bodies.at(a), world.bodies.at(b)) else {
                return;
            };
            if ba.kind == BodyKind::Dynamic && bb.kind == BodyKind::Dynamic {
                let lo = ba.mass_fine.0.min(bb.mass_fine.0).max(1);
                let hi = ba.mass_fine.0.max(bb.mass_fine.0);
                island.ratio = island.ratio.max(u32::try_from(hi / lo).unwrap_or(u32::MAX));
            } else if (ba.kind == BodyKind::Kinematic && ba.is_active())
                || (bb.kind == BodyKind::Kinematic && bb.is_active())
            {
                island.driven = true;
            }
            if let Some(j) = joint {
                island.joint = true;
                match j.kind {
                    JointKind::Spherical {
                        cone: None,
                        twist: None,
                    } => {
                        island.balls += 1;
                        // Two short lever arms are the signature of a short link.
                        let short = Fixed::from_ratio(1, 25);
                        island.short |= (j.frame_a.translation - ba.local_com).length_squared()
                            <= short * short
                            && (j.frame_b.translation - bb.local_com).length_squared()
                                <= short * short;
                    }
                    JointKind::Generic(six)
                        if j.pins()
                            && six.linear_spring.is_none()
                            && (six.drive.is_none() || j.drive_scale <= Fixed::ZERO)
                            && [six.twist, six.swing_y, six.swing_z]
                                .contains(&AxisMotion::Limited) =>
                    {
                        island.limited = true;
                    }
                    _ => island.driven = true,
                }
            } else if ba.kind != BodyKind::Dynamic || bb.kind != BodyKind::Dynamic {
                island.support = true;
                island.engaged |= engaged;
            }
        };
        for (_, _, j) in world.joints.iter().filter(|(_, _, j)| !j.broken) {
            edge(j.body_a.index(), j.body_b.index(), Some(j), false);
        }
        for p in world.pairs.iter().filter(|p| p.touching && !p.sensor) {
            edge(p.body_a.index(), p.body_b.index(), None, p.engaged);
        }
        let quiet = world.config.sleep_linear * Fixed::from_int(4);
        for (i, _, b) in world.bodies.iter() {
            if b.kind == BodyKind::Dynamic
                && (!b.can_sleep
                    || b.force != Vec3::ZERO
                    || b.torque != Vec3::ZERO
                    || b.lin_vel.length_squared() > quiet * quiet)
            {
                self.islands[self.parent[i as usize] as usize].moving = true;
            }
        }
        self.batch.clear();
        for island in &mut self.islands {
            island.batch = island.choose(world.config.allow_sleep);
        }
        let mut used = 0;
        for i in 0..n {
            let b = self.islands[self.parent[i] as usize].batch;
            self.batch.push(b);
            used |= 1 << b as u32;
        }
        used
    }
}

/// Working memory of the solver, reused from step to step. Holds no state.
#[derive(Debug, Default)]
pub(crate) struct SolverScratch {
    schedule: Schedule,
    bodies: Vec<SolverBody>,
    motion: Vec<Motion>,
    contacts: Vec<ContactConstraint>,
    joint_rows: Vec<Row>,
    joint_ranges: Vec<JointRange>,
    /// Union-find over solver bodies joined by spring rows: one entry per solver body.
    spring_group: Vec<u32>,
    /// Velocity change the spring rows' carried impulses would cause, per solver body.
    spring_delta: Vec<SolverBody>,
    /// Per spring group, the two sums of the warm-start line search (see `warm_start_springs`).
    spring_line: Vec<(i128, i128)>,
    /// Indices of the spring rows in `joint_rows`, sorted by group, and each group's range in it.
    spring_rows: Vec<u32>,
    spring_ranges: Vec<(u32, u32)>,
    /// Per spring row (same order as `spring_rows`): position bias, preconditioned residual
    /// and search direction of the conjugate-gradient solve.
    spring_bias: Vec<Fixed>,
    spring_z: Vec<Fixed>,
    spring_p: Vec<Fixed>,
    /// Per spring group: the factor of its system, rebuilt each step (both passes share it).
    spring_direct: Vec<DirectFactor>,
    /// Per spring group (same order as `spring_ranges`): the group's root solver body.
    spring_roots: Vec<u32>,
    /// Residuals, impulse steps and free rows of the direct solve of one group.
    spring_residual: Vec<Fixed>,
    spring_step: Vec<Fixed>,
    spring_free: Vec<u32>,
    /// Per spring group: the share of its lock rows' position correction applied in this
    /// substep (negative until worked out; see `SpringSolve::correction_share`).
    spring_share: Vec<Fixed>,
    /// Slot and start-of-step centre of mass of every dynamic body that was solved.
    pub(crate) start_poses: Vec<(u32, Vec3)>,
    /// This step's clusters of welded bodies, each solved as one body.
    pub(crate) clusters: Clusters,
    weld_loads: crate::weld::WeldLoads,
    /// Per cluster: its solver body, and the solver slot it was given.
    cluster_bodies: Vec<ClusterBody>,
    cluster_slots: Vec<u32>,
    /// Per solver slot: the centre of mass its velocities and lever arms refer to.
    slot_com: Vec<Vec3>,
    /// Sum over substeps before multiplying by h, so even slow spins are resolved.
    spin_sum: Vec<Vec3>,
}

fn mask(v: Vec3, locks: AxisLocks, x: AxisLocks, y: AxisLocks, z: AxisLocks) -> Vec3 {
    Vec3::new(
        if locks.contains(x) { Fixed::ZERO } else { v.x },
        if locks.contains(y) { Fixed::ZERO } else { v.y },
        if locks.contains(z) { Fixed::ZERO } else { v.z },
    )
}

fn mask_lin(v: Vec3, locks: AxisLocks) -> Vec3 {
    mask(
        v,
        locks,
        AxisLocks::LIN_X,
        AxisLocks::LIN_Y,
        AxisLocks::LIN_Z,
    )
}

fn mask_ang(v: Vec3, locks: AxisLocks) -> Vec3 {
    mask(
        v,
        locks,
        AxisLocks::ANG_X,
        AxisLocks::ANG_Y,
        AxisLocks::ANG_Z,
    )
}

impl World {
    /// Fills the solver's body array; static and sleeping bodies share slot zero.
    fn gather_bodies(&mut self, s: &mut SolverScratch, h: Fixed, batch: Batch) {
        s.bodies.clear();
        s.motion.clear();

        s.slot_com.clear();
        s.bodies.push(SolverBody::FIXED);
        s.motion.push(Motion {
            dv: Vec3::ZERO,
            dw: Vec3::ZERO,
            lin_keep: Fixed::ONE,
            ang_keep: Fixed::ONE,
            rot: Quat::IDENTITY,
            rot_fine: [0, 0, 0, 1 << 62],
            body: u32::MAX,
            cluster: NONE,
            locks: AxisLocks::NONE,
            dynamic: false,
        });
        s.slot_com.push(Vec3::ZERO);
        let gravity = self.config.gravity;
        s.cluster_bodies.clear();
        for c in 0..s.clusters.ranges.len() {
            let body = self.cluster_body(&s.clusters, c, h);
            s.cluster_bodies.push(body);
        }
        s.cluster_slots.clear();
        s.cluster_slots.resize(s.cluster_bodies.len(), 0);
        for (index, _, body) in self.bodies.iter_mut() {
            if s.schedule.batch[index as usize] != batch {
                body.solver_index = 0;
                continue;
            }
            // Whatever does not move this step reports that it did not.
            body.step_lin_vel = Vec3::ZERO;
            body.step_ang_vel = Vec3::ZERO;
            let in_solver = match body.kind {
                BodyKind::Static => false,
                BodyKind::Kinematic => body.is_active(),
                BodyKind::Dynamic => !body.sleeping,
            };
            if !in_solver {
                body.solver_index = 0;
                continue;
            }
            let cluster = s
                .clusters
                .cluster
                .get(index as usize)
                .copied()
                .unwrap_or(NONE);
            if let Some(gathered) = s.cluster_bodies.get(cluster as usize) {
                // A part of a cluster: the cluster's root (its lowest slot, met first) brings
                // the cluster's one solver body; every part keeps its own start pose.
                if s.clusters.root[index as usize] == index {
                    s.cluster_slots[cluster as usize] = u32::try_from(s.bodies.len()).unwrap_or(0);
                    s.bodies.push(gathered.state);
                    s.motion.push(gathered.motion);
                    s.slot_com.push(gathered.com);
                }
                body.solver_index = s.cluster_slots[cluster as usize];
                s.start_poses.push((index, body.com));
                continue;
            }
            body.solver_index = u32::try_from(s.bodies.len()).unwrap_or(0);
            let dynamic = body.kind == BodyKind::Dynamic;
            let locks = body.locks;
            let mut state = SolverBody::FIXED;
            state.v = body.lin_vel;
            state.w = body.ang_vel;
            let mut motion = Motion {
                dv: Vec3::ZERO,
                dw: Vec3::ZERO,
                lin_keep: Fixed::ONE,
                ang_keep: Fixed::ONE,
                rot: body.rotation,
                rot_fine: body.rotation_fine,
                body: index,
                cluster: NONE,
                locks,
                dynamic,
            };
            if dynamic {
                state.v = mask_lin(state.v, locks);
                state.w = mask_ang(state.w, locks);
                let m = body.inv_mass;
                let zero_if = |l: AxisLocks| {
                    if locks.contains(l) {
                        crate::math::Hi::ZERO
                    } else {
                        m
                    }
                };
                state.inv_mass = HiVec3 {
                    x: zero_if(AxisLocks::LIN_X),
                    y: zero_if(AxisLocks::LIN_Y),
                    z: zero_if(AxisLocks::LIN_Z),
                };
                let rot: Mat3 = body.rotation.to_mat3();
                let mut inv = body.inv_inertia.rotated(&rot);
                for (axis, lock) in [AxisLocks::ANG_X, AxisLocks::ANG_Y, AxisLocks::ANG_Z]
                    .iter()
                    .enumerate()
                {
                    if locks.contains(*lock) {
                        for k in 0..3 {
                            inv.m[axis][k] = 0;
                            inv.m[k][axis] = 0;
                        }
                    }
                }
                state.inv_inertia = inv;
                let accel = gravity * body.gravity_scale + state.inv_mass.mul_vec(body.force);
                motion.dv = mask_lin(accel * h, locks);
                motion.dw = inv.mul_vec(body.torque).scale(h);
                motion.lin_keep = Fixed::ONE / (Fixed::ONE + h * body.lin_damping);
                motion.ang_keep = Fixed::ONE / (Fixed::ONE + h * body.ang_damping);
                s.start_poses.push((index, body.com));
            }
            s.bodies.push(state);
            s.motion.push(motion);
            s.slot_com.push(body.com);
        }
    }

    /// The one solver body of cluster `c`: the parts' combined mass, centre of mass and
    /// inertia (about that centre, in world axes), their momentum and angular momentum turned
    /// into the cluster's velocities, and their loads. The parts are placed as the welds'
    /// frames hold them relative to the root body, which keeps its own pose.
    fn cluster_body(&self, clusters: &Clusters, c: usize, h: Fixed) -> ClusterBody {
        let (start, end) = clusters.ranges[c];
        let members = &clusters.members[start as usize..end as usize];
        let root = members[0];
        let bits = |f: Fixed| i128::from(f.to_bits());
        let mut gathered = ClusterBody {
            state: SolverBody::FIXED,
            motion: Motion {
                dv: Vec3::ZERO,
                dw: Vec3::ZERO,
                lin_keep: Fixed::ONE,
                ang_keep: Fixed::ONE,
                rot: Quat::IDENTITY,
                rot_fine: [0, 0, 0, 1 << 62],
                body: root,
                cluster: u32::try_from(c).unwrap_or(NONE),
                locks: AxisLocks::NONE,
                dynamic: true,
            },
            com: Vec3::ZERO,
            local_com: Vec3::ZERO,
        };
        let Some(root_body) = self.bodies.at(root) else {
            return gathered;
        };
        let pose = root_body.transform();
        let place = |m: u32| pose * clusters.rel[m as usize];
        // Mass (32 fractional bits), first moments and momentum (48).
        let (mut mass, mut moment, mut momentum, mut force) =
            (0i128, [0i128; 3], [0i128; 3], Vec3::ZERO);
        for &m in members {
            let Some(b) = self.bodies.at(m) else { continue };
            let com = place(m).apply(b.local_com);
            let w = i128::from(b.mass_fine.0);
            mass += w;
            for (k, (x, v)) in [
                (com.x, b.lin_vel.x),
                (com.y, b.lin_vel.y),
                (com.z, b.lin_vel.z),
            ]
            .into_iter()
            .enumerate()
            {
                moment[k] += w * bits(x);
                momentum[k] += w * bits(v);
            }
            force += b.force;
        }
        if mass <= 0 {
            return gathered;
        }
        let per_mass = |v: i128| Fixed::from_bits(crate::math::sat(v / mass));
        let com = Vec3::new(
            per_mass(moment[0]),
            per_mass(moment[1]),
            per_mass(moment[2]),
        );
        let v = Vec3::new(
            per_mass(momentum[0]),
            per_mass(momentum[1]),
            per_mass(momentum[2]),
        );
        // Inertia about the centre of mass and angular momentum about it, 32 fractional bits.
        let mut inertia = [[0i128; 3]; 3];
        let (mut spin, mut torque) = ([0i128; 3], Vec3::ZERO);
        for &m in members {
            let Some(b) = self.bodies.at(m) else { continue };
            let at = place(m);
            let world = b.inertia.rotated(&at.rotation.to_mat3());
            let d = at.apply(b.local_com) - com;
            let w = i128::from(b.mass_fine.0);
            let dd = [bits(d.x), bits(d.y), bits(d.z)];
            let square = dd[0] * dd[0] + dd[1] * dd[1] + dd[2] * dd[2];
            for i in 0..3 {
                for j in 0..3 {
                    let parallel = if i == j { square } else { 0 } - dd[i] * dd[j];
                    inertia[i][j] += i128::from(world.m[i][j]) + ((w * parallel) >> 32);
                }
            }
            let own = world.mul_vec(b.ang_vel);
            let r = d.cross(b.lin_vel);
            for (k, (o, x)) in [(own.x.0, r.x), (own.y.0, r.y), (own.z.0, r.z)]
                .into_iter()
                .enumerate()
            {
                // Both terms with 32 fractional bits: m (32) times d × v (16), less 16.
                spin[k] += i128::from(o) + ((w * bits(x)) >> 16);
            }
            torque += b.torque + d.cross(b.force);
        }
        let mut world_inertia = crate::math::HiMat3::ZERO;
        for i in 0..3 {
            for j in 0..3 {
                world_inertia.m[i][j] = crate::math::sat(inertia[i][j]);
            }
        }
        let inv = world_inertia.inverse();
        // w = I⁻¹ L: 32 + 32 fractional bits, down to 16.
        let mut w = [Fixed::ZERO; 3];
        for (i, out) in w.iter_mut().enumerate() {
            let mut sum = 0i128;
            for (j, l) in spin.iter().enumerate() {
                sum = sum.saturating_add(i128::from(inv.m[i][j]).saturating_mul(*l >> 16));
            }
            *out = Fixed::from_bits(crate::math::sat(sum >> 32));
        }
        let inv_mass = crate::math::Hi(crate::math::sat((1i128 << 64) / mass));
        gathered.state.v = v;
        gathered.state.w = Vec3::new(w[0], w[1], w[2]);
        gathered.state.inv_mass = HiVec3 {
            x: inv_mass,
            y: inv_mass,
            z: inv_mass,
        };
        gathered.state.inv_inertia = inv;
        let accel =
            self.config.gravity * root_body.gravity_scale + gathered.state.inv_mass.mul_vec(force);
        gathered.motion.dv = accel * h;
        gathered.motion.dw = inv.mul_vec(torque).scale(h);
        gathered.motion.lin_keep = Fixed::ONE / (Fixed::ONE + h * root_body.lin_damping);
        gathered.motion.ang_keep = Fixed::ONE / (Fixed::ONE + h * root_body.ang_damping);
        gathered.motion.rot = root_body.rotation;
        gathered.motion.rot_fine = root_body.rotation_fine;
        gathered.com = com;
        gathered.local_com = pose.inverse_apply(com);
        gathered
    }

    /// Builds the rows of every manifold that touches an awake dynamic body.
    fn gather_contacts(&mut self, s: &mut SolverScratch, ctx: &RowCtx) {
        s.contacts.clear();
        let world_slop = self.config.linear_slop.max(Fixed::ZERO);
        for (pi, pair) in self.pairs.iter().enumerate() {
            if pair.sensor || !pair.touching {
                continue;
            }
            let (Some(ba), Some(bb)) = (
                self.bodies.at(pair.body_a.index()),
                self.bodies.at(pair.body_b.index()),
            ) else {
                continue;
            };
            let (ia, ib) = (ba.solver_index, bb.solver_index);
            let a_moves = ia != 0 && ba.kind == BodyKind::Dynamic;
            let b_moves = ib != 0 && bb.kind == BodyKind::Dynamic;
            // Two parts of one cluster move as one: nothing between them to solve.
            if (!a_moves && !b_moves) || ia == ib {
                continue;
            }
            let moving = if a_moves { pair.body_a } else { pair.body_b };
            let coupled = !s.joint_rows.is_empty()
                && s.schedule.islands[s.schedule.parent[moving.index() as usize] as usize]
                    .joint_rows;
            let (com_a, com_b) = (s.slot_com[ia as usize], s.slot_com[ib as usize]);
            let (sa, sb) = (s.bodies[ia as usize], s.bodies[ib as usize]);
            let (a, b) = ((ia, &sa), (ib, &sb));
            // The overlap a resting contact is allowed to keep must stay well inside the
            // thinner shape, or a coin or a sheet would sit wholly under the surface.
            let mut slop = world_slop;
            for collider in [pair.collider_a, pair.collider_b] {
                let inner = self
                    .colliders
                    .at(collider.index())
                    .map_or(Fixed::ZERO, |c| c.shape.inner_radius());
                if inner > Fixed::ZERO {
                    slop = slop.min(inner * Fixed::HALF);
                }
            }
            for (mi, m) in pair.manifolds.iter().enumerate() {
                if m.count == 0 {
                    continue;
                }
                let n = m.normal;
                let mut c = ContactConstraint {
                    coupled,
                    pair: u32::try_from(pi).unwrap_or(u32::MAX),
                    manifold: u32::try_from(mi).unwrap_or(u32::MAX),
                    normal: [Row::EMPTY; 4],
                    count: m.count,
                    tangent: [Row::EMPTY; 2],
                    twist: None,
                    roll: None,
                    friction: pair.friction,
                    twist_arm: Fixed::ZERO,
                    roll_arm: pair.rolling,
                    restitution: pair.restitution,
                    approach: [Fixed::ZERO; 4],
                    pending: [false; 4],
                    peak: [Fixed::ZERO; 4],
                    total: Fixed::ZERO,
                };
                let mut centre = Vec3::ZERO;
                for (k, p) in m.points().iter().enumerate() {
                    let (ra, rb) = (p.point - com_a, p.point - com_b);
                    let mut row = Row::contact(
                        ctx,
                        a,
                        b,
                        n,
                        -ra.cross(n),
                        rb.cross(n),
                        p.separation + slop,
                        !a_moves || !b_moves,
                    );
                    row.set_true_impulse(p.normal_impulse);
                    c.approach[k] = row.velocity(&s.bodies);
                    c.pending[k] = row.c0 > Fixed::ZERO && row.impulse == Fixed::ZERO;
                    c.normal[k] = row;
                    centre += p.point;
                }
                let inv_count = Fixed::from_ratio(1, i32::from(m.count));
                centre *= inv_count;
                let mut spread = Fixed::ZERO;
                for p in m.points() {
                    spread += length(p.point - centre);
                }
                spread *= inv_count;
                let (ra, rb) = (centre - com_a, centre - com_b);
                let (t1, t2) = tangents(n);
                for (k, t) in [t1, t2].iter().enumerate() {
                    let mut row = Row::friction(a, b, *t, -ra.cross(*t), rb.cross(*t));
                    row.set_true_impulse(m.tangent_impulse[k]);
                    c.tangent[k] = row;
                }
                c.twist_arm = pair.friction * spread + pair.spinning;
                if c.twist_arm > Fixed::ZERO {
                    let mut row = Row::friction(a, b, Vec3::ZERO, -n, n);
                    row.set_true_impulse(m.twist_impulse);
                    c.twist = Some(row);
                }
                if c.roll_arm > Fixed::ZERO {
                    let mut rows = [Row::EMPTY; 2];
                    for (k, t) in [t1, t2].iter().enumerate() {
                        rows[k] = Row::friction(a, b, Vec3::ZERO, -*t, *t);
                        rows[k].set_true_impulse(m.roll_impulse[k]);
                    }
                    c.roll = Some(rows);
                }
                s.contacts.push(c);
            }
        }
    }

    /// Builds the rows of every live joint that has an awake dynamic body.
    fn gather_joints(&mut self, s: &mut SolverScratch, ctx: &RowCtx) {
        s.joint_rows.clear();
        s.joint_ranges.clear();
        for (index, _, joint) in self.joints.iter() {
            if joint.broken
                || s.clusters
                    .internal
                    .get(index as usize)
                    .copied()
                    .unwrap_or(false)
            {
                continue;
            }
            let (Some(ba), Some(bb)) = (
                self.bodies.at(joint.body_a.index()),
                self.bodies.at(joint.body_b.index()),
            ) else {
                continue;
            };
            let a_moves = ba.solver_index != 0 && ba.kind == BodyKind::Dynamic;
            let b_moves = bb.solver_index != 0 && bb.kind == BodyKind::Dynamic;
            if !a_moves && !b_moves {
                continue;
            }
            let (sa, sb) = (
                s.bodies[ba.solver_index as usize],
                s.bodies[bb.solver_index as usize],
            );
            let side_a = self.joint_side(s, joint.body_a.index(), ba, joint.frame_a);
            let side_b = self.joint_side(s, joint.body_b.index(), bb, joint.frame_b);
            let start = s.joint_rows.len();
            joint.build_rows(
                ctx,
                JointBody {
                    index: ba.solver_index,
                    state: &sa,
                    com: side_a.com,
                    rot: side_a.rot,
                    local_com: side_a.local_com,
                },
                JointBody {
                    index: bb.solver_index,
                    state: &sb,
                    com: side_b.com,
                    rot: side_b.rot,
                    local_com: side_b.local_com,
                },
                &mut s.joint_rows,
            );
            let end = s.joint_rows.len();
            if end > start {
                let moving = if a_moves { joint.body_a } else { joint.body_b };
                let root = s.schedule.parent[moving.index() as usize];
                s.schedule.islands[root as usize].joint_rows = true;
                let (local_a, local_b) = (side_a.local, side_b.local);
                let (arm_a, arm_b) = (side_a.arm, side_b.arm);
                let gap = (side_b.com + arm_b) - (side_a.com + arm_a);
                let share = joint.lever_share(&sa, &sb);
                let pins = joint.pins();
                let (off_a, off_b, span) = crate::joint::lever_offsets(gap, share, pins);
                s.joint_ranges.push(JointRange {
                    joint: index,
                    start: u32::try_from(start).unwrap_or(u32::MAX),
                    end: u32::try_from(end).unwrap_or(u32::MAX),
                    a: ba.solver_index,
                    b: bb.solver_index,
                    local_a,
                    local_b,
                    arm_a,
                    arm_b,
                    gap,
                    share,
                    pins,
                    span,
                    frame: [0, 0, 0, 1 << 62],
                    lever_a: arm_a + off_a,
                    lever_b: arm_b + off_b,
                    levered: s.joint_rows[start..end].iter().any(|r| r.lin != Vec3::ZERO),
                    radial: s.joint_rows[start..end]
                        .iter()
                        .any(|r| r.anchor == AnchorError::Radial),
                    refreshed: false,
                });
            }
        }
    }

    /// How a joint's side on body `index` looks to the solver: for a body solved on its own,
    /// its own pose; for a part of a cluster, the cluster's centre of mass, the part's pose
    /// as the cluster holds it, and the anchor's lever arm in the cluster root's frame (the
    /// frame the cluster's orientation is integrated in).
    fn joint_side(
        &self,
        s: &SolverScratch,
        index: u32,
        body: &crate::body::Body,
        frame: Transform3,
    ) -> JointSide {
        let cluster = s
            .clusters
            .cluster
            .get(index as usize)
            .copied()
            .unwrap_or(NONE);
        let root = s.clusters.root.get(index as usize).copied().unwrap_or(NONE);
        if let (Some(gathered), Some(root_body)) =
            (s.cluster_bodies.get(cluster as usize), self.bodies.at(root))
        {
            let pose = root_body.transform() * s.clusters.rel[index as usize];
            let anchor = pose.apply(frame.translation);
            let arm = anchor - gathered.com;
            return JointSide {
                com: gathered.com,
                rot: pose.rotation,
                local_com: frame.translation - pose.rotation.inverse_rotate(arm),
                local: root_body.rotation.inverse_rotate(arm),
                arm,
            };
        }
        let local = frame.translation - body.local_com;
        JointSide {
            com: body.com,
            rot: body.rotation,
            local_com: body.local_com,
            local,
            arm: body.rotation.rotate(local),
        }
    }

    /// The substepped soft-constraint solver, then write-back of poses and velocities.
    pub(crate) fn solve(&mut self, s: &mut SolverScratch, dt: Fixed) {
        // Keep the same membership through the final continuous collision sweep,
        // even for welds that break under this step's load.
        self.find_clusters(&mut s.clusters);
        let used = s.schedule.partition(self);
        s.start_poses.clear();
        for batch in [
            Batch::Normal,
            Batch::Rope8,
            Batch::Rope16,
            Batch::Rope32,
            Batch::Stack,
            Batch::Settle,
        ] {
            if used & (1 << batch as u32) != 0 {
                self.solve_batch(s, dt, batch);
            }
        }
        if used.count_ones() > 1 {
            s.start_poses.sort_unstable_by_key(|(i, _)| *i);
        }
        self.joint_breaks.sort_unstable();
    }

    fn solve_batch(&mut self, s: &mut SolverScratch, dt: Fixed, batch: Batch) {
        let minimum = match batch {
            Batch::Rope8 | Batch::Stack => 8,
            Batch::Rope16 => 16,
            Batch::Rope32 => 32,
            _ => 1,
        };
        let maximum = (dt.to_bits() / crate::step::MIN_SUBSTEP_BITS).clamp(1, 64) as u32;
        let substeps = self.config.substeps.max(minimum).min(maximum);
        let count = Fixed::from_int(i32::try_from(substeps).unwrap_or(1));
        let h = dt / count;
        let inv_h = Fixed::ONE / h;
        // A soft row is only stable below a quarter of the substep rate.
        let ceiling = inv_h * Fixed::from_ratio(1, 4);
        // A light support's contact compliance sets the sink of a stack.
        // At high contrast, stiffen the support and iterate the two interfaces
        // together until its weight reaches the floor within the substep.
        let hz = if batch == Batch::Stack {
            self.config.contact_hertz * Fixed::from_int(3)
        } else {
            self.config.contact_hertz
        };
        let contact_hertz = hz.min(ceiling);
        let static_hertz = (hz * Fixed::from_int(2)).min(ceiling);
        let ctx = RowCtx {
            h,
            inv_h,
            dt: h * count,
            joint_soft: Softness::new(self.config.joint_hertz, self.config.joint_damping_ratio, h),
            limit_soft: Softness::new(
                self.config.joint_hertz.min(ceiling),
                self.config.joint_damping_ratio,
                h,
            ),
            contact_soft: Softness::new(contact_hertz, self.config.contact_damping_ratio, h),
            static_soft: Softness::new(static_hertz, self.config.contact_damping_ratio, h),
            max_push: self.config.contact_push_velocity.max(Fixed::ZERO),
        };
        self.gather_bodies(s, h, batch);
        self.gather_joints(s, &ctx);
        self.gather_contacts(s, &ctx);
        if batch == Batch::Settle {
            s.spin_sum.clear();
            s.spin_sum.resize(s.bodies.len(), Vec3::ZERO);
        }
        let trace_welds = batch == Batch::Normal && s.clusters.breakable;
        if trace_welds {
            s.weld_loads.begin(&s.clusters);
        }

        let SolverScratch {
            bodies,
            motion,
            contacts,
            joint_rows,
            joint_ranges,
            spring_group,
            spring_delta,
            spring_line,
            spring_rows,
            spring_ranges,
            spring_bias,
            spring_z,
            spring_p,
            spring_direct,
            spring_roots,
            spring_residual,
            spring_step,
            spring_free,
            spring_share,
            ..
        } = s;
        let joint_sweeps = self.config.joint_iterations.clamp(1, 16);
        let flip = self.tick & 1 == 1;
        // Bodies connected through spring rows form the groups the warm start is scaled over.
        let has_springs = joint_rows.iter().any(|r| r.kind == RowKind::Spring);
        spring_group.clear();
        spring_group.extend(0..u32::try_from(bodies.len()).unwrap_or(u32::MAX));
        spring_rows.clear();
        spring_ranges.clear();
        spring_roots.clear();
        if has_springs {
            for row in joint_rows.iter() {
                if row.kind == RowKind::Spring && row.a != 0 && row.b != 0 {
                    let (ra, rb) = (
                        group_root(spring_group, row.a),
                        group_root(spring_group, row.b),
                    );
                    if ra != rb {
                        spring_group[ra.max(rb) as usize] = ra.min(rb);
                    }
                }
            }
            for (i, row) in joint_rows.iter().enumerate() {
                if row.kind == RowKind::Spring {
                    spring_rows.push(u32::try_from(i).unwrap_or(u32::MAX));
                }
            }
            // Group by connected component; ties keep row order, so the result is deterministic.
            let key = |i: u32, group: &mut [u32]| {
                let row = &joint_rows[i as usize];
                (group_root(group, if row.a != 0 { row.a } else { row.b }), i)
            };
            spring_rows.sort_unstable_by_key(|i| key(*i, spring_group));
            let mut start = 0usize;
            while start < spring_rows.len() {
                let root = key(spring_rows[start], spring_group).0;
                let mut end = start + 1;
                while end < spring_rows.len() && key(spring_rows[end], spring_group).0 == root {
                    end += 1;
                }
                spring_ranges.push((start as u32, end as u32));
                spring_roots.push(root);
                start = end;
            }
        }
        if spring_direct.len() < spring_ranges.len() {
            spring_direct.resize_with(spring_ranges.len(), DirectFactor::default);
        }
        for factor in spring_direct.iter_mut().take(spring_ranges.len()) {
            factor.built = false;
        }
        let mut springs = SpringSolve {
            rows: spring_rows,
            ranges: spring_ranges,
            delta: spring_delta,
            bias: spring_bias,
            z: spring_z,
            p: spring_p,
            direct: spring_direct,
            residual: spring_residual,
            step: spring_step,
            free: spring_free,
            share: spring_share,
            h,
        };
        for _ in 0..substeps {
            for (body, m) in bodies.iter_mut().zip(motion.iter()) {
                if m.dynamic {
                    let (v, w) = (body.v + m.dv, body.w + m.dw);
                    body.v = v * m.lin_keep;
                    body.w = mask_ang(w * m.ang_keep, m.locks);
                    if trace_welds && m.cluster != NONE {
                        s.weld_loads.damped(m.cluster, v - body.v, w - body.w);
                    }
                }
            }
            // Joints and contacts are solved in turn several times (`joint_iterations`): the
            // joint groups exactly, the limits, motors and contacts by Gauss-Seidel sweeps of
            // alternating direction, so that what one side does reaches the other within the
            // substep (a figure standing on light feet needs the contacts in the loop).
            for row in joint_rows.iter() {
                if row.kind != RowKind::Spring {
                    row.warm_start(bodies);
                }
            }
            for c in contacts.iter() {
                for row in &c.normal[..c.count as usize] {
                    row.warm_start(bodies);
                }
                c.tangent[0].warm_start(bodies);
                c.tangent[1].warm_start(bodies);
                if let Some(row) = &c.twist {
                    row.warm_start(bodies);
                }
                if let Some(rows) = &c.roll {
                    rows[0].warm_start(bodies);
                    rows[1].warm_start(bodies);
                }
            }
            if has_springs {
                warm_start_springs(joint_rows, bodies, springs.delta, spring_group, spring_line);
            }
            // Each group's share of position correction is worked out afresh every substep.
            springs.share.clear();
            springs.share.resize(springs.ranges.len(), -Fixed::ONE);
            for sweep in 0..joint_sweeps {
                // Joint groups first (lock, spring and drive rows, all together and exactly);
                // then one Gauss-Seidel pass over the limit and motor rows.
                springs.solve(joint_rows, bodies, false);
                if sweep % 2 == 0 {
                    for row in joint_rows.iter_mut() {
                        if row.kind != RowKind::Spring {
                            row.solve(bodies, true, inv_h);
                        }
                    }
                } else {
                    for row in joint_rows.iter_mut().rev() {
                        if row.kind != RowKind::Spring {
                            row.solve(bodies, true, inv_h);
                        }
                    }
                }
                if sweep + 1 < joint_sweeps && !joint_rows.is_empty() {
                    for c in contacts.iter_mut().filter(|c| c.coupled) {
                        solve_contact(c, bodies, true, inv_h, sweep % 2 == 0);
                    }
                }
            }
            springs.solve(joint_rows, bodies, false);
            if batch == Batch::Stack {
                refine_stack(contacts, bodies, true, inv_h);
            }
            // Odd ticks sweep the contacts the other way round, so whatever bias a sweep
            // direction has does not add up tick after tick.
            if flip {
                for c in contacts.iter_mut().rev() {
                    solve_contact(c, bodies, true, inv_h, false);
                }
            } else {
                for c in contacts.iter_mut() {
                    solve_contact(c, bodies, true, inv_h, true);
                }
            }
            if batch == Batch::Settle {
                for (sum, body) in s.spin_sum.iter_mut().zip(bodies.iter()) {
                    *sum += body.w;
                }
            }
            for (body, m) in bodies.iter_mut().zip(motion.iter_mut()) {
                if m.body == u32::MAX {
                    continue;
                }
                body.dp += body.v * h;
                body.dth += body.w * h;
                if body.w != Vec3::ZERO {
                    m.rot_fine = crate::math::integrate_fine(m.rot_fine, body.w, h);
                    m.rot = crate::math::coarse_quat(m.rot_fine);
                }
            }
            // The relax pass and the next substep's solve act at the poses the bodies have
            // now: joints whose bodies have turned are re-measured here, between the two.
            remeasure_joints(
                &ctx,
                joint_ranges,
                joint_rows,
                bodies,
                motion,
                spring_group,
                spring_roots,
                springs.direct,
            );
            // The relax pass runs back to front: together with the solve pass it makes one
            // symmetric sweep, which carries loads along chains of constraints in both directions.
            if flip {
                for c in contacts.iter_mut() {
                    solve_contact(c, bodies, false, inv_h, true);
                }
            } else {
                for c in contacts.iter_mut().rev() {
                    solve_contact(c, bodies, false, inv_h, false);
                }
            }
            if batch == Batch::Stack {
                refine_stack(contacts, bodies, false, inv_h);
            }
            for row in joint_rows.iter_mut().rev() {
                if row.kind != RowKind::Spring {
                    row.solve(bodies, false, inv_h);
                }
            }
            springs.solve(joint_rows, bodies, true);
            // The final projection of a pin can drive a limb back into a
            // stop or contact it just left. At low speed, converge those rows
            // together, without feeding any position bias back into velocity.
            if batch == Batch::Settle {
                for i in 0..4 {
                    for c in contacts.iter_mut() {
                        solve_contact(c, bodies, false, inv_h, i % 2 == 0);
                    }
                    for row in joint_rows.iter_mut().filter(|r| r.kind == RowKind::Limit) {
                        row.solve(bodies, false, inv_h);
                    }
                    springs.solve(joint_rows, bodies, true);
                }
            }
            if trace_welds {
                for r in joint_ranges.iter() {
                    if let Some(j) = self.joints.at(r.joint) {
                        for row in &joint_rows[r.start as usize..r.end as usize] {
                            s.weld_loads.external(
                                j.body_a.index(),
                                j.body_b.index(),
                                row,
                                row.true_impulse(),
                            );
                        }
                    }
                }
                for c in contacts.iter() {
                    let p = &self.pairs[c.pair as usize];
                    for row in c.normal[..c.count as usize]
                        .iter()
                        .chain(&c.tangent)
                        .chain(&c.twist)
                        .chain(c.roll.iter().flatten())
                    {
                        s.weld_loads.external(
                            p.body_a.index(),
                            p.body_b.index(),
                            row,
                            row.true_impulse(),
                        );
                    }
                }
            }
            for c in contacts.iter_mut() {
                for k in 0..c.count as usize {
                    let impulse = c.normal[k].true_impulse();
                    c.peak[k] = c.peak[k].max(impulse);
                    c.total += impulse;
                }
            }
        }
        // Restitution: reflect the approach speed the contact had before the solve.
        let threshold = self.config.restitution_threshold;
        for c in contacts.iter_mut() {
            if c.restitution <= Fixed::ZERO {
                continue;
            }
            for k in 0..c.count as usize {
                if c.approach[k] > -threshold || c.peak[k] <= Fixed::ZERO {
                    continue;
                }
                let row = &mut c.normal[k];
                let vn = row.velocity(bodies);
                let delta = -(row.eff * (vn + c.restitution * c.approach[k]));
                let next = (row.impulse + delta).max(Fixed::ZERO);
                let applied = next - row.impulse;
                let before = row.true_impulse();
                row.impulse = next;
                row.apply(bodies, applied);
                // The bounce is part of the impulse the contact applied in the step.
                c.total += row.true_impulse() - before;
                if trace_welds {
                    let p = &self.pairs[c.pair as usize];
                    s.weld_loads.external(
                        p.body_a.index(),
                        p.body_b.index(),
                        row,
                        row.true_impulse() - before,
                    );
                }
            }
        }

        // Store impulses for the next step's warm start.
        for c in &s.contacts {
            let Some(pair) = self.pairs.get_mut(c.pair as usize) else {
                continue;
            };
            pair.step_impulse += c.total;
            for k in 0..c.count as usize {
                pair.step_approach = pair.step_approach.max(-c.approach[k]);
            }
            let Some(m) = pair.manifolds.get_mut(c.manifold as usize) else {
                continue;
            };
            for k in 0..c.count as usize {
                m.points[k].normal_impulse = c.normal[k].true_impulse();
            }
            m.tangent_impulse = [c.tangent[0].true_impulse(), c.tangent[1].true_impulse()];
            m.twist_impulse = c.twist.map_or(Fixed::ZERO, |r| r.true_impulse());
            m.roll_impulse = c.roll.map_or([Fixed::ZERO; 2], |r| {
                [r[0].true_impulse(), r[1].true_impulse()]
            });
        }
        for range in &s.joint_ranges {
            let index = range.joint;
            let rows = &s.joint_rows[range.start as usize..range.end as usize];
            let generation = self.joints.generation_at(index);
            if let Some(joint) = self.joints.at_mut(index) {
                if joint.finish(rows, inv_h, range.lever_b) {
                    self.joint_breaks
                        .push(JointHandle::from_parts(index, generation));
                }
            }
        }

        // Write poses and velocities back.
        let inv_dt = Fixed::ONE / ctx.dt;
        let (max_lin, max_ang) = (
            self.config.max_linear_velocity,
            self.config.max_angular_velocity,
        );
        if batch == Batch::Normal {
            // Clear each internal weld's prior load. It must start from zero if it
            // returns to the row solver on a later step.
            for (index, _, joint) in self.joints.iter_mut() {
                if s.clusters
                    .internal
                    .get(index as usize)
                    .copied()
                    .unwrap_or(false)
                {
                    joint.applied_force = Fixed::ZERO;
                    joint.applied_torque = Fixed::ZERO;
                    joint.impulses = [crate::math::Hi::ZERO; crate::joint::MAX_JOINT_ROWS];
                }
            }
            if trace_welds {
                for (state, m) in s
                    .bodies
                    .iter()
                    .zip(&s.motion)
                    .filter(|(_, m)| m.cluster != NONE)
                {
                    let c = m.cluster as usize;
                    let group = s.cluster_bodies[c];
                    let (lo, hi) = s.clusters.ranges[c];
                    let pose = Transform3::new(-m.rot.rotate(group.local_com), m.rot);
                    for &part in &s.clusters.members[lo as usize..hi as usize] {
                        // Place each part relative to the final centre of mass.
                        let relative = pose * s.clusters.rel[part as usize];
                        s.weld_loads.motion(
                            self, part, group.com, state.v, state.w, relative, h, count, m.cluster,
                        );
                    }
                }
                s.weld_loads.finish(self, &s.clusters, &s.slot_com, inv_dt);
            }
        }
        for (state, m) in s.bodies.iter().zip(s.motion.iter()) {
            if m.body == u32::MAX {
                continue;
            }
            if m.cluster != NONE {
                self.write_cluster(&s.clusters, &s.cluster_bodies, state, m, (max_lin, max_ang));
                continue;
            }
            let generation = self.bodies.generation_at(m.body);
            let Some(body) = self.bodies.at_mut(m.body) else {
                continue;
            };
            if m.dynamic {
                let cap = |world: Fixed, own: Fixed| {
                    if own > Fixed::ZERO {
                        world.min(own)
                    } else {
                        world
                    }
                };
                body.lin_vel = state.v.clamp_length(cap(max_lin, body.max_linear_velocity));
                body.ang_vel = state
                    .w
                    .clamp_length(cap(max_ang, body.max_angular_velocity));
                if batch == Batch::Settle {
                    // A limb wedged between a stop and the floor can end each
                    // step turning even while the two constraints undo one
                    // another's motion. Keep the final spin only to the extent
                    // that the step actually turned the body that way. Scaling
                    // down along the same axis cannot add kinetic energy.
                    let average = s.spin_sum[body.solver_index as usize] * (Fixed::ONE / count);
                    let speed = body.ang_vel.length_squared();
                    if speed > Fixed::ZERO && speed < Fixed::from_int(4) {
                        let net = body.ang_vel.dot(average);
                        if net < speed {
                            body.ang_vel *= crate::math::div(net.max(Fixed::ZERO), speed);
                        }
                    }
                }
                body.step_lin_vel = body.lin_vel;
                body.step_ang_vel = body.ang_vel;
                body.com += state.dp;
                body.rotation = m.rot;
                body.rotation_fine = m.rot_fine;
                body.sync_origin();
            } else if let Some(target) = body.kinematic_target.take() {
                body.position = target.translation;
                body.set_rotation(target.rotation);
                body.sync_com();
                // It moved at the derived velocity; it stops at the target.
                body.step_lin_vel = body.lin_vel;
                body.step_ang_vel = body.ang_vel;
                body.lin_vel = Vec3::ZERO;
                body.ang_vel = Vec3::ZERO;
            } else {
                body.step_lin_vel = body.lin_vel;
                body.step_ang_vel = body.ang_vel;
                body.com += state.dp;
                body.rotation = m.rot;
                body.rotation_fine = m.rot_fine;
                body.sync_origin();
            }
            self.refresh_colliders(BodyHandle::from_parts(m.body, generation));
        }
    }

    /// Writes a cluster's motion back to its parts: the root body follows the cluster's
    /// centre of mass and orientation, every other part keeps its pose relative to the root,
    /// and each moves with the cluster's rigid velocity at its own centre of mass.
    fn write_cluster(
        &mut self,
        clusters: &Clusters,
        gathered: &[ClusterBody],
        state: &SolverBody,
        m: &Motion,
        (max_lin, max_ang): (Fixed, Fixed),
    ) {
        let Some(&(start, end)) = clusters.ranges.get(m.cluster as usize) else {
            return;
        };
        let Some(cluster) = gathered.get(m.cluster as usize) else {
            return;
        };
        let v = state.v.clamp_length(max_lin);
        let w = state.w.clamp_length(max_ang);
        let com = cluster.com + state.dp;
        let pose = Transform3::new(com - m.rot.rotate(cluster.local_com), m.rot);
        for &part in &clusters.members[start as usize..end as usize] {
            let generation = self.bodies.generation_at(part);
            let Some(body) = self.bodies.at_mut(part) else {
                continue;
            };
            if part == m.body {
                body.position = pose.translation;
                body.rotation = m.rot;
                body.rotation_fine = m.rot_fine;
            } else {
                let placed = pose * clusters.rel[part as usize];
                body.position = placed.translation;
                body.set_rotation(placed.rotation);
            }
            body.sync_com();
            body.lin_vel = v + w.cross(body.com - com);
            body.ang_vel = w;
            body.step_lin_vel = body.lin_vel;
            body.step_ang_vel = body.ang_vel;
            self.refresh_colliders(BodyHandle::from_parts(part, generation));
        }
    }
}

/// The solve of all lock, spring and drive rows of each connected group of jointed bodies.
///
/// Why the default configuration is stable at any stiffness, mass ratio and chain length:
///
/// - Every joint row that holds a position (a lock) is a spring too — the soft constraint
///   of the joint frequency, with a stiffness proportional to the row's effective mass
///   (see `Row::equality`) — and every drive and joint spring is integrated implicitly.
///   The implicit-Euler step of a set of springs is one symmetric positive-definite linear
///   system, `(J M⁻¹ Jᵀ + Γ) λ = -(J v + bias)`; its exact solution is the minimum of a
///   convex quadratic and adds no energy, whatever the stiffness or damping.
/// - That holds only if the system is solved *together*. Swept one row at a time with a
///   carried-over guess, a stiff row acts on a stale picture of its neighbours, and on a
///   chain of four or more stiff joints that lag fed energy in faster than damping took it
///   out. So each group is factored once per step (`DirectFactor`, a fixed-point
///   Cholesky factorisation) and solved exactly every time; groups too large for that, or
///   whose factor cannot be formed, fall back to conjugate gradients.
/// - Carried-over impulses are scaled by an exact line search before use (see
///   `warm_start_springs`), so starting from them is never worse than starting from zero.
/// - Lock rows are equally soft in both passes, with a compliance of at least
///   `2^-LOCK_STIFFEST` of their diagonal (see `Row::equality`), so the matrix is positive
///   definite with a bounded condition even when rows are redundant (closed loops, two
///   joints on one pair): there is no singular direction for rounding to blow up, and
///   redundant rows share their load. In the relax pass they carry no position
///   correction, so the velocity the position correction produced is removed before it
///   can become motion. Both passes have the same matrix and share one factor.
/// - Rows that are still swept one at a time (limits, motors, contacts) keep their
///   stiffness below a quarter of the substep rate, the bound for such sweeps.
struct SpringSolve<'a> {
    rows: &'a [u32],
    ranges: &'a [(u32, u32)],
    delta: &'a mut Vec<SolverBody>,
    bias: &'a mut Vec<Fixed>,
    z: &'a mut Vec<Fixed>,
    p: &'a mut Vec<Fixed>,
    direct: &'a mut Vec<DirectFactor>,
    residual: &'a mut Vec<Fixed>,
    step: &'a mut Vec<Fixed>,
    free: &'a mut Vec<u32>,
    share: &'a mut Vec<Fixed>,
    /// Substep length, seconds.
    h: Fixed,
}

/// The most a group's position correction may turn any of its bodies in one substep, radians.
///
/// A joint that has drifted open is closed by a velocity the solve pass adds and the relax
/// pass takes away again, so the bodies move by the correction over one substep along
/// Jacobians that are exact only for small turns. A long rope or chain pulled nearly
/// straight can close a gap of a few millimetres only by turning its light links a long
/// way (the linear model finds that cheap), and a correction that turns a link by a large
/// fraction of a radian opens new gaps of its own, which the next substep corrects the same
/// way: a 60-link rope released from horizontal tore itself apart that way. So a group's
/// correction is scaled down, as a whole, until no body turns further than this, and until
/// the gaps its turns open (see [`CORRECTION_DRIFT`]) are small beside the ones it closes;
/// the gaps then close over a few substeps instead of one.
const CORRECTION_TURN: Fixed = Fixed::from_ratio(1, 10);

/// The largest second-order drift a group's position correction may cause, as a share of
/// the largest error it corrects. A body turned by `θ` moves a point at lever arm `r` off
/// the straight line the Jacobian assumes by about `r θ² / 2`.
const CORRECTION_DRIFT: Fixed = Fixed::from_ratio(1, 4);

/// Lock-row errors below this (metres or radians, about a tenth of a millimetre) are
/// corrected in full without working out how far the correction turns the bodies.
const SMALL_ERROR: Fixed = Fixed::from_bits(8);

/// Exact solves of each group in the relax pass (see `SpringSolve::solve_group`).
const RELAX_REFINEMENTS: u32 = 8;

/// Most conjugate-gradient iterations spent on one group in one call.
const SPRING_ITERATIONS: u32 = 32;

impl SpringSolve<'_> {
    /// One solve of every group. In the relax pass (`relax`) lock rows carry no position
    /// correction, as in the soft step: whatever velocity the position correction gave the
    /// bodies is taken out again before the next substep, so holding a joint together
    /// never adds energy. Springs the user asked for keep their law in both.
    fn solve(&mut self, rows: &mut [Row], bodies: &mut [SolverBody], relax: bool) {
        if self.rows.is_empty() {
            return;
        }
        let n = self.rows.len();
        // The solve pass overwrites the bias on its first sweep and the
        // relax pass replaces it after integration. The conjugate direction
        // starts with beta = 0, and both users of delta reset touched slots.
        self.bias.resize(n, Fixed::ZERO);
        self.z.resize(n, Fixed::ZERO);
        self.p.resize(n, Fixed::ZERO);
        self.delta.resize(bodies.len(), SolverBody::FIXED);
        for (group, &(start, end)) in self.ranges.iter().enumerate() {
            self.solve_group(rows, bodies, start as usize, end as usize, group, relax);
        }
    }

    /// Brings the group's factor up to date for its free rows (built on first use in a step,
    /// rebuilt when the set of rows held at their caps changes or the group's Jacobians are
    /// re-measured). Returns whether it can be used.
    fn prepare_factor(
        &mut self,
        rows: &[Row],
        bodies: &[SolverBody],
        start: usize,
        end: usize,
        slot: usize,
    ) -> bool {
        let Some(factor) = self.direct.get_mut(slot) else {
            return false;
        };
        self.free.clear();
        for k in start..end {
            let row = &rows[self.rows[k] as usize];
            if row.impulse > row.lo && row.impulse < row.hi {
                self.free.push(k as u32);
            }
        }
        if !factor.built || factor.set != *self.free {
            factor.set.clear();
            factor.set.extend_from_slice(self.free);
            factor.build(rows, self.rows, bodies);
        }
        factor.ok
    }

    /// The share, in `[0, 1]`, of the lock rows' position correction (`self.bias` of the
    /// lock rows, without their target velocities) that turns no body of the group further
    /// than [`CORRECTION_TURN`] in a substep, and whose second-order drift stays within
    /// [`CORRECTION_DRIFT`] of the largest error. Works out the correction alone with the
    /// group's factor and measures the turn it gives each body. A group whose errors are all
    /// tiny, or that cannot be solved directly, gets the whole correction.
    fn correction_share(
        &mut self,
        rows: &[Row],
        bodies: &[SolverBody],
        start: usize,
        end: usize,
        slot: usize,
    ) -> Fixed {
        let mut largest = Fixed::ZERO;
        for k in start..end {
            let row = &rows[self.rows[k] as usize];
            if row.lock {
                largest = largest.max(row.error(bodies).abs());
            }
        }
        if largest <= SMALL_ERROR || !self.prepare_factor(rows, bodies, start, end, slot) {
            return Fixed::ONE;
        }
        // `prepare_factor` found the factor at `slot`.
        let factor = &mut self.direct[slot];
        self.residual.clear();
        for &k in &factor.idx {
            let row = &rows[self.rows[k as usize] as usize];
            self.residual.push(if row.lock {
                row.vel - self.bias[k as usize]
            } else {
                Fixed::ZERO
            });
        }
        self.step.resize(factor.idx.len(), Fixed::ZERO);
        if factor
            .solve(rows, self.rows, self.residual, self.step)
            .is_none()
        {
            return Fixed::ONE;
        }
        for k in start..end {
            let row = &rows[self.rows[k] as usize];
            self.delta[row.a as usize] = SolverBody::FIXED;
            self.delta[row.b as usize] = SolverBody::FIXED;
        }
        for (i, &k) in factor.idx.iter().enumerate() {
            if self.step[i] != Fixed::ZERO {
                rows[self.rows[k as usize] as usize].apply(self.delta, self.step[i]);
            }
        }
        // The fastest turn, and the largest drift a turn causes at a row's lever arm (the
        // angular Jacobian of an anchor row is the lever arm across the row's direction; that
        // of an angular row is a unit axis, and its error is in radians).
        let (mut turn, mut drift) = (Fixed::ZERO, Fixed::ZERO);
        for k in start..end {
            let row = &rows[self.rows[k] as usize];
            for (body, ang) in [(row.a, row.ang_a), (row.b, row.ang_b)] {
                if body != 0 {
                    let t = length(self.delta[body as usize].w) * self.h;
                    turn = turn.max(t);
                    drift = drift.max(length(ang) * t * t * Fixed::HALF);
                }
            }
        }
        // The share scales the turn linearly and the drift quadratically.
        let mut share = Fixed::ONE;
        if turn > CORRECTION_TURN {
            share = crate::math::div(CORRECTION_TURN, turn);
        }
        let allowed = largest * CORRECTION_DRIFT;
        if drift > allowed {
            share = share.min(crate::math::div(allowed, drift));
        }
        share
    }

    /// One exact solve of the group's free rows with the group's factor (see
    /// `prepare_factor`). Both passes share it: they differ only in the right-hand side.
    /// Returns whether the residual was already at most `settled` (then nothing is
    /// applied), or `None` if the group cannot be solved directly.
    fn solve_direct(
        &mut self,
        rows: &mut [Row],
        bodies: &mut [SolverBody],
        start: usize,
        end: usize,
        slot: usize,
        relax: bool,
        settled: Fixed,
    ) -> Option<bool> {
        if !self.prepare_factor(rows, bodies, start, end, slot) {
            return None;
        }
        // `prepare_factor` found the factor at `slot`.
        let factor = &mut self.direct[slot];
        self.residual.clear();
        let mut largest = Fixed::ZERO;
        for &k in &factor.idx {
            let row = &rows[self.rows[k as usize] as usize];
            let mut r = -(row.velocity(bodies) + self.bias[k as usize]);
            if !(relax && row.lock) {
                r -= row.compliance(row.impulse);
            }
            // A spring or drive on a light part moves its velocity by several steps of the
            // number format for one step of its impulse; the solve cannot settle it finer than
            // that, so it counts as settled within two such steps.
            let grain = if row.lock || row.eff <= Fixed::ZERO {
                Fixed::ZERO
            } else {
                Fixed::from_bits(2 * ((1 << 16) / row.eff.to_bits().max(1)))
            };
            largest = largest.max(r.abs() - grain);
            self.residual.push(r);
        }
        if largest <= settled {
            // Already solved to the resolution of the number format.
            return Some(true);
        }
        self.step.resize(factor.idx.len(), Fixed::ZERO);
        factor.solve(rows, self.rows, self.residual, self.step)?;
        for (i, &k) in factor.idx.iter().enumerate() {
            let step = self.step[i];
            if step != Fixed::ZERO {
                let row = &mut rows[self.rows[k as usize] as usize];
                row.impulse += step;
                row.apply(bodies, step);
            }
        }
        Some(false)
    }

    fn solve_group(
        &mut self,
        rows: &mut [Row],
        bodies: &mut [SolverBody],
        start: usize,
        end: usize,
        slot: usize,
        relax: bool,
    ) {
        let bits = |v: Fixed| i128::from(v.to_bits());
        // Positions do not move between solve sweeps. Reuse the drift and
        // its already scaled correction until the next integration.
        let first = !relax && self.share[slot] < Fixed::ZERO;
        // A row held at its force cap leaves the system; one Gauss-Seidel update tells
        // whether it comes back inside.
        for k in start..end {
            let row = &mut rows[self.rows[k] as usize];
            if row.impulse <= row.lo || row.impulse >= row.hi {
                row.solve(bodies, true, Fixed::ZERO);
            }
            if first || relax {
                self.bias[k] = if relax && row.lock {
                    row.vel
                } else {
                    row.error(bodies) * row.rate + row.vel
                };
            }
        }
        // The solve pass closes drifted joints by no more than turns the bodies a little.
        if first {
            let share = self.correction_share(rows, bodies, start, end, slot);
            self.share[slot] = share;
            if share < Fixed::ONE {
                for k in start..end {
                    let row = &rows[self.rows[k] as usize];
                    if row.lock {
                        self.bias[k] = (self.bias[k] - row.vel) * share + row.vel;
                    }
                }
            }
        }
        let free = |row: &Row| row.impulse > row.lo && row.impulse < row.hi;
        // Solved exactly, and no row pushed past its cap: nothing is left to iterate on.
        // The relax pass wants the lock rows rigid (no velocity error left), but a rigid
        // system with redundant rows is singular. So it is solved with the same regularised
        // factor as the solve pass, a few times over, each time from the velocities the last
        // solve left (a proximal-point iteration): every well-determined direction converges
        // to the rigid answer within a part in a million, while a redundant direction, whose
        // residual is zero by construction, is never pushed at all.
        let passes = if relax { RELAX_REFINEMENTS } else { 1 };
        // A velocity error below a quarter of a millimetre per second is not worth another solve.
        let settled = Fixed::from_bits(16);
        let mut exact = true;
        for _ in 0..passes {
            match self.solve_direct(rows, bodies, start, end, slot, relax, settled) {
                Some(true) => break,
                Some(false) => {}
                None => {
                    exact = false;
                    break;
                }
            }
        }
        let exact = exact
            && (start..end).all(|k| {
                let row = &rows[self.rows[k] as usize];
                row.impulse >= row.lo && row.impulse <= row.hi
            });
        let mut previous = 0i128;
        let mut first = 0i128;
        let mut converged = exact;
        for iteration in 0..if exact { 0 } else { SPRING_ITERATIONS } {
            // Residual straight from the bodies' velocities, so rounding cannot accumulate in it.
            let mut rz = 0i128;
            // What the residual measure reads when every row is solved to within the steps of
            // the number format (a velocity step, and a position step times the row's bias
            // rate): below this there is nothing left to gain.
            let mut floor = 16i128;
            for k in start..end {
                let row = &rows[self.rows[k] as usize];
                if !free(row) {
                    self.z[k] = Fixed::ZERO;
                    continue;
                }
                let r = -(row.velocity(bodies) + self.bias[k]) - row.compliance(row.impulse);
                // Impulses are in each row's own unit (`Row::shift`); the sums are in joules.
                self.z[k] = row.eff_soft * r;
                rz = rz.saturating_add((bits(r) * bits(self.z[k])) >> row.shift);
                let noise = 8 + (bits(row.rate) >> 16).min(1 << 24);
                floor = floor.saturating_add(
                    bits(row.eff_soft).saturating_mul(noise * noise) >> (16 + row.shift),
                );
            }
            if iteration == 0 {
                first = rz;
            }
            if rz <= floor || rz <= first >> 20 {
                converged = true;
                break;
            }
            // Out of iterations: good enough if the error (an energy) came down by a few
            // hundred times or sits near the noise floor. (The measure itself need not fall
            // at every iteration; conjugate gradients only promises that the error does.)
            if iteration + 1 == SPRING_ITERATIONS {
                converged = rz <= (first >> 8).max(floor * 16);
            }
            // A residual measure that rose means rounding has spoiled the search direction:
            // restart from steepest descent, which always lowers the objective.
            let beta = if iteration == 0 || rz >= previous {
                Fixed::ZERO
            } else {
                Fixed::from_bits(crate::math::sat(rz.saturating_mul(1 << 16) / previous))
            };
            for k in start..end {
                self.p[k] = self.z[k] + beta * self.p[k];
            }
            // The system matrix applied to the search direction, through the bodies.
            for k in start..end {
                let row = &rows[self.rows[k] as usize];
                self.delta[row.a as usize] = SolverBody::FIXED;
                self.delta[row.b as usize] = SolverBody::FIXED;
            }
            for k in start..end {
                let row = &rows[self.rows[k] as usize];
                if self.p[k] != Fixed::ZERO {
                    row.apply(self.delta, self.p[k]);
                }
            }
            let mut curvature = 0i128;
            for k in start..end {
                let row = &rows[self.rows[k] as usize];
                let response = row.velocity(self.delta) + row.compliance(self.p[k]);
                curvature =
                    curvature.saturating_add((bits(self.p[k]) * bits(response)) >> row.shift);
            }
            if curvature <= 0 {
                break;
            }
            // With the diagonal preconditioner an exact step is of order one; anything far
            // above that is a quotient of rounding noise.
            let alpha = Fixed::from_bits(crate::math::sat(rz.saturating_mul(1 << 16) / curvature))
                .min(Fixed::from_int(8));
            let mut moved = false;
            for k in start..end {
                let step = alpha * self.p[k];
                if step != Fixed::ZERO {
                    let row = &mut rows[self.rows[k] as usize];
                    row.impulse += step;
                    row.apply(bodies, step);
                    moved = true;
                }
            }
            if !moved {
                // Every step is below one unit of the number format: as solved as it can be.
                converged = rz <= (first >> 8).max(floor * 16);
                break;
            }
            previous = rz;
        }
        // Force caps: bring anything past its cap back to it.
        for k in start..end {
            let row = &mut rows[self.rows[k] as usize];
            row.stale = !converged;
            let capped = row.impulse.max(row.lo).min(row.hi);
            if capped != row.impulse {
                row.apply(bodies, capped - row.impulse);
                row.impulse = capped;
            }
        }
    }
}

/// How far (radians) a jointed body may turn within a step before its joints are
/// re-measured from the bodies' poses (2⁻¹² rad, a seventieth of a degree).
///
/// Until then a joint's rows act through the lever arms of the start of the step and its
/// errors follow the motion to first order. That is exact only while the bodies have barely
/// turned. Joint rows far stiffer than the substep rate, solved against Jacobians gone stale
/// over a few degrees of turn, tore long ropes apart. A spinning assembly whose joints
/// pushed through lever arms of an earlier pose lost its spin, because the two impulses of a
/// joint then no longer share a line of action. And a chain that swung slowly enough to
/// stay under a coarser threshold (a third of a degree) in some steps and not in others
/// gained energy at every switch between stale and fresh Jacobians, enough to double the
/// swing of a lightly pushed hanging rope within a minute; keeping a joint fresh for a while
/// after it last turned that far (a hysteresis of 30 steps) still gained a little. Once a
/// body has turned this far, its joints are re-measured after every substep's integration
/// and their groups refactored, so only bodies that are all but still keep the rows of the
/// start of the step.
const REMEASURE_TURN: Fixed = Fixed::from_bits(16);

/// A turn as long as [`REMEASURE_TURN`] has a component at least this large (its length
/// over √3, rounded down), so testing the largest component against this re-measures a
/// joint no later than testing the length would, and at most √3 times earlier, without a
/// square root per body and substep.
const REMEASURE_COMPONENT: Fixed = Fixed::from_bits(9);

/// Re-measures every joint whose bodies have turned (or whose distance rows have swung) by
/// [`REMEASURE_TURN`] since the step began, from the poses the bodies have now: the lever
/// arms of every row with a linear part, the direction of distance rows, and the exact
/// anchor error of point and distance rows (the other rows' errors carry on from where
/// they were). Marks the factor of every group whose rows changed as stale.
#[allow(clippy::too_many_arguments)]
fn remeasure_joints(
    ctx: &RowCtx,
    ranges: &mut [JointRange],
    rows: &mut [Row],
    bodies: &[SolverBody],
    motion: &[Motion],
    group: &mut [u32],
    roots: &[u32],
    direct: &mut [DirectFactor],
) {
    for range in ranges.iter_mut().filter(|r| r.levered) {
        let (a, b) = (range.a as usize, range.b as usize);
        // The anchor rows' axes turned with the point the rows acted at in this substep.
        let turn =
            (bodies[a].w * range.share + bodies[b].w * (Fixed::ONE - range.share)) * range.span;
        if range.pins && turn != Vec3::ZERO {
            range.frame = crate::math::integrate_fine(range.frame, turn, ctx.h);
        }
        let turned = |slot: usize, local: Vec3, arm: Vec3| {
            if slot == 0 {
                Vec3::ZERO
            } else {
                motion[slot].rot.rotate(local) - arm
            }
        };
        let turned_far = |v: Vec3| v.x.abs().max(v.y.abs()).max(v.z.abs()) >= REMEASURE_COMPONENT;
        let far = range.refreshed || turned_far(bodies[a].dth) || turned_far(bodies[b].dth);
        if !far && !range.radial {
            continue;
        }
        let (turned_a, turned_b) = (
            turned(a, range.local_a, range.arm_a),
            turned(b, range.local_b, range.arm_b),
        );
        let moved = (bodies[b].dp - bodies[a].dp) + turned_b - turned_a;
        let gap = range.gap + moved;
        // A distance joint's direction also swings with the bodies' relative motion.
        if !far && length(moved) < REMEASURE_TURN * length(range.gap) {
            continue;
        }
        range.refreshed = true;
        // The points the rows act at, from each centre of mass.
        let (off_a, off_b, span) = crate::joint::lever_offsets(gap, range.share, range.pins);
        let lever_a = range.arm_a + turned_a + off_a;
        let lever_b = range.arm_b + turned_b + off_b;
        range.span = span;
        let (radial, direction) = if range.radial {
            (
                length(gap) - length(range.gap),
                crate::math::normalize(gap).map(|(n, _)| n),
            )
        } else {
            (Fixed::ZERO, None)
        };
        // The anchor rows hold the gap along axes that turn with the point the rows act at
        // (`range.frame`). Measured along those axes, the gap's rate of change is exactly what
        // the rows' Jacobians say it is; along axes fixed in the world it would not be, and
        // the error the rows close would differ from the one they act on by the gap times
        // the turn.
        let frame = crate::math::coarse_quat(range.frame).to_mat3();
        let mut changed = false;
        for row in &mut rows[range.start as usize..range.end as usize] {
            if row.lin == Vec3::ZERO {
                // A pure torque: nothing about it depends on where the bodies are.
                continue;
            }
            let exact = match row.anchor {
                AnchorError::Point => {
                    let u = frame.cols[crate::joint::anchor_index(row.slot)];
                    row.set_jacobian(ctx, bodies, u, -lever_a.cross(u), lever_b.cross(u));
                    u.dot(gap)
                }
                // Along the gap between the anchors, or against it (a maximum).
                AnchorError::Radial => {
                    let along = row.lin.dot(gap) >= Fixed::ZERO;
                    let n = direction.map_or(row.lin, |n| if along { n } else { -n });
                    row.set_jacobian(ctx, bodies, n, -lever_a.cross(n), lever_b.cross(n));
                    row.c_start + if along { radial } else { -radial }
                }
                // The same direction, pushed through the lever arms the bodies have now.
                AnchorError::Linear => {
                    let before = row.error(bodies);
                    let u = row.lin;
                    let ang_a = row.ang_a + (range.lever_a - lever_a).cross(u);
                    let ang_b = row.ang_b + (lever_b - range.lever_b).cross(u);
                    row.set_jacobian(ctx, bodies, u, ang_a, ang_b);
                    before
                }
            };
            row.c0 = exact - row.drift(bodies);
            changed |= row.kind == RowKind::Spring;
        }
        range.lever_a = lever_a;
        range.lever_b = lever_b;
        if changed {
            // This joint's Jacobians changed: its group's factor is stale (and only that one).
            let body = if range.a != 0 { range.a } else { range.b };
            let root = group_root(group, body);
            if let Ok(g) = roots.binary_search(&root) {
                if let Some(factor) = direct.get_mut(g) {
                    factor.built = false;
                }
            }
        }
    }
}

fn refine_stack(
    contacts: &mut [ContactConstraint],
    bodies: &mut [SolverBody],
    bias: bool,
    inv_h: Fixed,
) {
    for pass in 0..7 {
        for c in contacts.iter_mut() {
            solve_contact(c, bodies, bias, inv_h, pass % 2 == 0);
        }
    }
}

fn group_root(group: &mut [u32], mut i: u32) -> u32 {
    while group[i as usize] != i {
        let up = group[group[i as usize] as usize];
        group[i as usize] = up;
        i = up;
    }
    i
}

/// Re-applies the impulses the spring and drive rows ended the last substep with, scaled so
/// that doing so can never be worse than starting them from zero.
///
/// The implicit step of all spring rows together minimises a convex quadratic `D(λ)` (the
/// dual of the implicit-Euler energy). Sweeping the rows only ever lowers `D`, and from
/// `D <= D(0) = 0` it follows that the kinetic energy the rows add in a substep is at most
/// the potential energy they store, and that pure dampers add none: no stiffness, damping,
/// mass ratio or chain length can make the step gain energy without bound. A carried-over
/// impulse `λ₀` has no such property by itself: once the motion has reversed, it is a force
/// from a past state, and a few sweeps of a long chain do not undo it. So the carried
/// impulses of each connected group are multiplied by the one factor `s` in `[0, 1]` that
/// minimises `D(s λ₀)` — an exact line search: `s = -(λ₀·r) / (λ₀·(K + Γ) λ₀)`, with `r` the
/// rows' residual at zero impulse. That keeps `D <= 0`, and where the carried impulses are
/// still right (a held pose, a steady load) it gives `s = 1` and the full benefit.
fn warm_start_springs(
    rows: &mut [Row],
    bodies: &mut [SolverBody],
    delta: &mut Vec<SolverBody>,
    group: &mut [u32],
    line: &mut Vec<(i128, i128)>,
) {
    delta.clear();
    delta.resize(bodies.len(), SolverBody::FIXED);
    line.clear();
    line.resize(bodies.len(), (0, 0));
    for row in rows.iter_mut() {
        if row.kind == RowKind::Spring {
            if row.stale {
                // The last solve of this row's group did not converge: carry nothing over.
                row.impulse = Fixed::ZERO;
            } else if row.impulse != Fixed::ZERO {
                row.apply(delta, row.impulse);
            }
        }
    }
    for row in rows.iter() {
        if row.kind != RowKind::Spring || row.impulse == Fixed::ZERO {
            continue;
        }
        let g = group_root(group, if row.a != 0 { row.a } else { row.b }) as usize;
        let impulse = i128::from(row.impulse.to_bits());
        // Residual of the row at zero impulse, and the row's own response to the carried set.
        let residual = row.velocity(bodies) + row.error(bodies) * row.rate + row.vel;
        let response = row.velocity(delta) + row.compliance(row.impulse);
        line[g].0 = line[g]
            .0
            .saturating_add((impulse * i128::from(residual.to_bits())) >> row.shift);
        line[g].1 = line[g]
            .1
            .saturating_add((impulse * i128::from(response.to_bits())) >> row.shift);
    }
    // Every row in one component has the same line-search scale.
    for entry in line.iter_mut() {
        let (slope, curvature) = *entry;
        let scale = if curvature <= 0 || slope >= 0 {
            Fixed::ZERO
        } else if -slope >= curvature {
            Fixed::ONE
        } else {
            Fixed::from_bits(crate::math::sat(
                slope.saturating_neg().saturating_mul(1 << 16) / curvature,
            ))
        };
        entry.0 = i128::from(scale.to_bits());
    }
    for row in rows.iter_mut() {
        if row.kind != RowKind::Spring || row.impulse == Fixed::ZERO {
            continue;
        }
        let g = group_root(group, if row.a != 0 { row.a } else { row.b }) as usize;
        row.impulse *= Fixed::from_bits(line[g].0 as i64);
        row.warm_start(bodies);
    }
}

/// One Gauss-Seidel pass over a manifold. Forwards: the normal rows in order, then friction
/// inside the cone they allow, then torsional and rolling friction. Backwards: the same
/// rows in the opposite order, so that a forward pass followed by a backward one treats
/// the points of a manifold symmetrically and no corner is systematically favoured.
fn solve_contact(
    c: &mut ContactConstraint,
    bodies: &mut [SolverBody],
    use_bias: bool,
    inv_h: Fixed,
    forward: bool,
) {
    if forward {
        let load = solve_normals(c, bodies, use_bias, inv_h, true);
        solve_friction(c, bodies, inv_h, load);
    } else {
        // Friction first, against the load the normals currently carry.
        let mut load = Fixed::ZERO;
        for row in &c.normal[..c.count as usize] {
            load += row.true_impulse();
        }
        solve_friction(c, bodies, inv_h, load);
        solve_normals(c, bodies, use_bias, inv_h, false);
    }
}

/// Solves a manifold's normal rows in index order or the reverse; returns their total impulse.
fn solve_normals(
    c: &mut ContactConstraint,
    bodies: &mut [SolverBody],
    use_bias: bool,
    inv_h: Fixed,
    forward: bool,
) -> Fixed {
    let count = c.count as usize;
    let mut load = Fixed::ZERO;
    for step in 0..count {
        let k = if forward { step } else { count - 1 - step };
        let row = &mut c.normal[k];
        if c.pending[k] {
            let before = row.velocity(bodies);
            row.solve(bodies, use_bias, inv_h);
            if row.impulse > Fixed::ZERO {
                c.approach[k] = before;
                c.pending[k] = false;
            }
        } else {
            row.solve(bodies, use_bias, inv_h);
        }
        load += row.true_impulse();
    }
    load
}

/// Solves a manifold's friction rows against the normal load `load`.
fn solve_friction(c: &mut ContactConstraint, bodies: &mut [SolverBody], inv_h: Fixed, load: Fixed) {
    let limit = c.friction * load;
    // Solve both tangents without bounds, then clamp the pair to the friction circle so
    // sliding friction has the same strength in every direction.
    for row in &mut c.tangent {
        row.lo = -crate::row::UNBOUNDED;
        row.hi = crate::row::UNBOUNDED;
        debug_assert_eq!(row.kind, RowKind::Motor);
        row.solve(bodies, false, inv_h);
    }
    let (t0, t1) = (c.tangent[0].true_impulse(), c.tangent[1].true_impulse());
    if t0 * t0 + t1 * t1 > limit * limit {
        let scale = crate::math::div(limit, length(Vec3::new(t0, t1, Fixed::ZERO)));
        for (k, row) in c.tangent.iter_mut().enumerate() {
            row.drive_to(bodies, if k == 0 { t0 * scale } else { t1 * scale });
        }
    }
    if let Some(row) = &mut c.twist {
        let cap = c.twist_arm * load;
        row.set_bounds(-cap, cap);
        row.solve(bodies, false, inv_h);
    }
    if let Some(rows) = &mut c.roll {
        for row in rows {
            let cap = c.roll_arm * load;
            row.set_bounds(-cap, cap);
            row.solve(bodies, false, inv_h);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::Hi;

    fn lock(bodies: &[SolverBody]) -> Row {
        let h = Fixed::from_ratio(1, 240);
        let rigid = Softness::new(Fixed::ZERO, Fixed::ZERO, h);
        let ctx = RowCtx {
            dt: h,
            h,
            inv_h: Fixed::ONE / h,
            joint_soft: rigid,
            contact_soft: rigid,
            static_soft: rigid,
            limit_soft: rigid,
            max_push: Fixed::ONE,
        };
        Row::equality(
            &ctx,
            (0, &bodies[0]),
            (1, &bodies[1]),
            Vec3::X,
            Vec3::ZERO,
            Vec3::ZERO,
            Fixed::ONE,
        )
    }

    fn solve_rows(rows: &mut [Row], bodies: &mut [SolverBody], factors: &mut Vec<DirectFactor>) {
        let count = rows.len() as u32;
        let mut springs = SpringSolve {
            rows: &(0..count).collect::<Vec<_>>(),
            ranges: &[(0, count)],
            delta: &mut Vec::new(),
            bias: &mut Vec::new(),
            z: &mut Vec::new(),
            p: &mut Vec::new(),
            direct: factors,
            residual: &mut Vec::new(),
            step: &mut Vec::new(),
            free: &mut Vec::new(),
            share: &mut vec![-Fixed::ONE],
            h: Fixed::from_ratio(1, 240),
        };
        springs.solve(rows, bodies, false);
    }

    #[test]
    fn contradictory_rows_stall_and_discard_their_warm_start() {
        let mut bodies = [SolverBody::FIXED; 2];
        bodies[1].inv_mass.x = Hi(1 << 32);
        let mut rows = [lock(&bodies); 2];
        // With no factor, iterate. Two opposing targets leave zero net
        // motion and the tiny compliance response rounds down to zero.
        rows[0].vel = Fixed::from_bits(1000);
        rows[1].vel = -rows[0].vel;
        solve_rows(&mut rows, &mut bodies, &mut Vec::new());
        assert!(rows.iter().all(|r| r.stale));
        assert_eq!(bodies[1].v, Vec3::ZERO);
        rows[0].impulse = Fixed::ONE;
        warm_start_springs(
            &mut rows,
            &mut bodies,
            &mut Vec::new(),
            &mut [0, 1],
            &mut Vec::new(),
        );
        assert_eq!(rows[0].impulse, Fixed::ZERO);
        assert_eq!(bodies[1].v, Vec3::ZERO);
    }

    #[test]
    fn sub_grain_steps_in_a_redundant_group_are_already_settled() {
        let mut bodies = [SolverBody::FIXED; 2];
        bodies[1].inv_mass.x = Hi(1 << 32);
        let mut row = lock(&bodies);
        // Sharing a 16-unit correction among 64 rows takes a quarter
        // of the smallest representable impulse in each row.
        row.vel = Fixed::from_bits(16);
        let mut rows = vec![row; 64];
        solve_rows(&mut rows, &mut bodies, &mut Vec::new());
        assert!(rows.iter().all(|r| !r.stale && r.impulse == Fixed::ZERO));
        assert_eq!(bodies[1].v, Vec3::ZERO);
    }

    #[test]
    fn unrepresentable_correction_cannot_apply_a_partial_solution() {
        let mut bodies = [SolverBody::FIXED; 2];
        bodies[1].inv_mass.x = Hi(1 << 28);
        let rows = [lock(&bodies)];
        let mut springs = SpringSolve {
            rows: &[0],
            ranges: &[(0, 1)],
            delta: &mut vec![SolverBody::FIXED; 2],
            bias: &mut vec![Fixed::from_bits(i64::MAX / 2)],
            z: &mut Vec::new(),
            p: &mut Vec::new(),
            direct: &mut vec![DirectFactor::default()],
            residual: &mut Vec::new(),
            step: &mut Vec::new(),
            free: &mut Vec::new(),
            share: &mut Vec::new(),
            h: Fixed::from_ratio(1, 240),
        };
        let share = springs.correction_share(&rows, &bodies, 0, 1, 0);
        assert!(springs.direct[0].ok);
        assert_eq!(share, Fixed::ONE);
        assert_eq!(springs.delta[1].v, Vec3::ZERO);
        assert_eq!(springs.step[0], Fixed::ZERO);
    }
}
