//! The substepped soft-constraint solver: gathering bodies, contact rows and joint rows,
//! the solve and relax passes, and writing poses and velocities back.

use crate::body::{AxisLocks, BodyKind};
use crate::direct::DirectFactor;
use crate::handle::{BodyHandle, JointHandle};
use crate::joint::JointBody;
use crate::math::{HiVec3, length, tangents};
use crate::row::{AnchorError, Row, RowCtx, RowKind, Softness, SolverBody};
use crate::world::World;
use renew_fixed::{Fixed, Mat3, Quat, Vec3};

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
    /// Slot of the body this solver body mirrors.
    body: u32,
    locks: AxisLocks,
    dynamic: bool,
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
    /// Whether any row asked for its error to follow the anchors exactly.
    exact: bool,
    /// Whether the anchors have been re-measured this step (and so must keep being).
    refreshed: bool,
}

/// The rows of one manifold.
#[derive(Clone, Copy, Debug)]
struct ContactConstraint {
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

/// Working memory of the solver, reused from step to step. Holds no state.
#[derive(Debug, Default)]
pub(crate) struct SolverScratch {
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
    /// Slot and start-of-step centre of mass of every dynamic body that was solved.
    pub(crate) start_poses: Vec<(u32, Vec3)>,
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
    fn gather_bodies(&mut self, s: &mut SolverScratch, h: Fixed) {
        s.bodies.clear();
        s.motion.clear();
        s.start_poses.clear();
        s.bodies.push(SolverBody::FIXED);
        s.motion.push(Motion {
            dv: Vec3::ZERO,
            dw: Vec3::ZERO,
            lin_keep: Fixed::ONE,
            ang_keep: Fixed::ONE,
            rot: Quat::IDENTITY,
            rot_fine: [0, 0, 0, 1 << 62],
            body: u32::MAX,
            locks: AxisLocks::NONE,
            dynamic: false,
        });
        let gravity = self.config.gravity;
        for (index, _, body) in self.bodies.iter_mut() {
            let in_solver = match body.kind {
                BodyKind::Static => false,
                BodyKind::Kinematic => body.is_active(),
                BodyKind::Dynamic => !body.sleeping,
            };
            if !in_solver {
                body.solver_index = 0;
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
        }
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
            if !a_moves && !b_moves {
                continue;
            }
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
                    let (ra, rb) = (p.point - ba.com, p.point - bb.com);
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
                let (ra, rb) = (centre - ba.com, centre - bb.com);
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
            if joint.broken {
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
            let start = s.joint_rows.len();
            joint.build_rows(
                ctx,
                JointBody {
                    index: ba.solver_index,
                    state: &sa,
                    com: ba.com,
                    rot: ba.rotation,
                    local_com: ba.local_com,
                },
                JointBody {
                    index: bb.solver_index,
                    state: &sb,
                    com: bb.com,
                    rot: bb.rotation,
                    local_com: bb.local_com,
                },
                &mut s.joint_rows,
            );
            let end = s.joint_rows.len();
            if end > start {
                let local_a = joint.frame_a.translation - ba.local_com;
                let local_b = joint.frame_b.translation - bb.local_com;
                let (arm_a, arm_b) = (ba.rotation.rotate(local_a), bb.rotation.rotate(local_b));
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
                    gap: (bb.com + arm_b) - (ba.com + arm_a),
                    exact: s.joint_rows[start..end]
                        .iter()
                        .any(|r| r.anchor != AnchorError::Linear),
                    refreshed: false,
                });
            }
        }
    }

    /// The substepped soft-constraint solver, then write-back of poses and velocities.
    pub(crate) fn solve(&mut self, s: &mut SolverScratch, dt: Fixed) {
        let substeps = self.config.substeps.clamp(1, 64);
        let h = dt / Fixed::from_int(i32::try_from(substeps).unwrap_or(1));
        let inv_h = Fixed::ONE / h;
        // A soft row is only stable below a quarter of the substep rate.
        let ceiling = inv_h * Fixed::from_ratio(1, 4);
        let contact_hertz = self.config.contact_hertz.min(ceiling);
        let static_hertz = (self.config.contact_hertz * Fixed::from_int(2)).min(ceiling);
        let ctx = RowCtx {
            h,
            inv_h,
            dt: h * Fixed::from_int(i32::try_from(substeps).unwrap_or(1)),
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
        self.gather_bodies(s, h);
        self.gather_contacts(s, &ctx);
        self.gather_joints(s, &ctx);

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
        spring_direct.resize_with(spring_ranges.len(), DirectFactor::default);
        for factor in spring_direct.iter_mut() {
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
        };
        for substep in 0..substeps {
            for (body, m) in bodies.iter_mut().zip(motion.iter()) {
                if m.dynamic {
                    body.v = (body.v + m.dv) * m.lin_keep;
                    body.w = mask_ang((body.w + m.dw) * m.ang_keep, m.locks);
                }
            }
            if substep > 0 {
                // Re-measure the anchors of pinned joints from the bodies' current orientations.
                // First-order tracking is exact only while a body has barely turned: joint rows
                // far stiffer than the substep rate, solved against Jacobians gone stale over a
                // few degrees of turn, tore long ropes apart. So once a body has turned 0.005 rad
                // (a third of a degree) its joints are re-measured, and its group refactored.
                let turned_far = Fixed::from_ratio(1, 40_000); // 0.005 rad, squared
                for range in joint_ranges.iter_mut().filter(|r| r.exact) {
                    let (a, b) = (range.a as usize, range.b as usize);
                    if !range.refreshed
                        && bodies[a].dth.length_squared() < turned_far
                        && bodies[b].dth.length_squared() < turned_far
                    {
                        continue;
                    }
                    range.refreshed = true;
                    let turned = |slot: usize, local: Vec3, arm: Vec3| {
                        if slot == 0 {
                            Vec3::ZERO
                        } else {
                            motion[slot].rot.rotate(local) - arm
                        }
                    };
                    let (turned_a, turned_b) = (
                        turned(a, range.local_a, range.arm_a),
                        turned(b, range.local_b, range.arm_b),
                    );
                    let moved = (bodies[b].dp - bodies[a].dp) + turned_b - turned_a;
                    // The lever arms as they are now: the anchor rows act along these.
                    let (arm_a, arm_b) = (range.arm_a + turned_a, range.arm_b + turned_b);
                    let radial = length(range.gap + moved) - length(range.gap);
                    let mut rebuilt = false;
                    for row in &mut joint_rows[range.start as usize..range.end as usize] {
                        let exact = match row.anchor {
                            AnchorError::Linear => continue,
                            AnchorError::Point => {
                                let u = row.lin;
                                row.set_angular(&ctx, bodies, -arm_a.cross(u), arm_b.cross(u));
                                rebuilt = true;
                                moved.dot(u)
                            }
                            // The row direction is the start-of-step gap direction, or its opposite.
                            AnchorError::Radial => {
                                if row.lin.dot(range.gap) >= Fixed::ZERO {
                                    radial
                                } else {
                                    -radial
                                }
                            }
                        };
                        row.c0 = row.c_start + exact - row.drift(bodies);
                    }
                    if rebuilt {
                        // This joint's Jacobians changed: its group's factor is stale (and
                        // only that one).
                        let body = if range.a != 0 { range.a } else { range.b };
                        let root = group_root(spring_group, body);
                        if let Ok(g) = spring_roots.binary_search(&root) {
                            if let Some(factor) = springs.direct.get_mut(g) {
                                factor.built = false;
                            }
                        }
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
                    for c in contacts.iter_mut() {
                        solve_contact(c, bodies, true, inv_h, sweep % 2 == 0);
                    }
                }
            }
            springs.solve(joint_rows, bodies, false);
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
            for row in joint_rows.iter_mut().rev() {
                if row.kind != RowKind::Spring {
                    row.solve(bodies, false, inv_h);
                }
            }
            springs.solve(joint_rows, bodies, true);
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
                row.impulse = next;
                row.apply(bodies, applied);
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
                if joint.finish(rows, inv_h, range.arm_b) {
                    self.joint_breaks
                        .push(JointHandle::from_parts(index, generation));
                }
            }
        }

        // Write poses and velocities back.
        let (max_lin, max_ang) = (
            self.config.max_linear_velocity,
            self.config.max_angular_velocity,
        );
        for (state, m) in s.bodies.iter().zip(s.motion.iter()) {
            if m.body == u32::MAX {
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
                body.com += state.dp;
                body.rotation = m.rot;
                body.rotation_fine = m.rot_fine;
                body.sync_origin();
            } else if let Some(target) = body.kinematic_target.take() {
                body.position = target.translation;
                body.set_rotation(target.rotation);
                body.sync_com();
                body.lin_vel = Vec3::ZERO;
                body.ang_vel = Vec3::ZERO;
            } else {
                body.com += state.dp;
                body.rotation = m.rot;
                body.rotation_fine = m.rot_fine;
                body.sync_origin();
            }
            self.refresh_colliders(BodyHandle::from_parts(m.body, generation));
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
}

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
        self.bias.clear();
        self.bias.resize(n, Fixed::ZERO);
        self.z.clear();
        self.z.resize(n, Fixed::ZERO);
        self.p.clear();
        self.p.resize(n, Fixed::ZERO);
        self.delta.clear();
        self.delta.resize(bodies.len(), SolverBody::FIXED);
        for (group, &(start, end)) in self.ranges.iter().enumerate() {
            self.solve_group(rows, bodies, start as usize, end as usize, group, relax);
        }
    }

    /// One exact solve of the group's free rows with the group's factor (built on first use
    /// in a step, rebuilt when the set of rows held at their caps changes or the group's
    /// Jacobians are re-measured). Both passes share it: they differ only in the
    /// right-hand side. Returns whether the residual was already at most `settled` (then
    /// nothing is applied), or `None` if the group cannot be solved directly.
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
        let factor = self.direct.get_mut(slot)?;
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
        if !factor.ok {
            return None;
        }
        self.residual.clear();
        let mut largest = Fixed::ZERO;
        for &k in &factor.idx {
            let row = &rows[self.rows[k as usize] as usize];
            let mut r = -(row.velocity(bodies) + self.bias[k as usize]);
            if !(relax && row.lock) {
                r -= row.compliance(row.impulse);
            }
            largest = largest.max(r.abs());
            self.residual.push(r);
        }
        if largest <= settled {
            // Already solved to the resolution of the number format.
            return Some(true);
        }
        self.step.clear();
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
        // A row held at its force cap leaves the system; one Gauss-Seidel update tells
        // whether it comes back inside.
        for k in start..end {
            let row = &mut rows[self.rows[k] as usize];
            if row.impulse <= row.lo || row.impulse >= row.hi {
                row.solve(bodies, true, Fixed::ZERO);
            }
            self.bias[k] = if relax && row.lock {
                row.vel
            } else {
                row.error(bodies) * row.rate + row.vel
            };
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
    for row in rows.iter_mut() {
        if row.kind != RowKind::Spring || row.impulse == Fixed::ZERO {
            continue;
        }
        let g = group_root(group, if row.a != 0 { row.a } else { row.b }) as usize;
        let (slope, curvature) = line[g];
        let scale = if curvature <= 0 || slope >= 0 {
            Fixed::ZERO
        } else if -slope >= curvature {
            Fixed::ONE
        } else {
            Fixed::from_bits(crate::math::sat(
                slope.saturating_neg().saturating_mul(1 << 16) / curvature,
            ))
        };
        row.impulse *= scale;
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
