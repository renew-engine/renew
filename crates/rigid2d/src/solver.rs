//! Contact constraints for the soft step: prepare, warm start, solve with
//! and without bias, restitution, and storing impulses for the next step.
//!
//! The anchors are fixed at the start of the step; the current separation
//! of each point is rebuilt every substep from the bodies' accumulated
//! motion, so the manifold is computed once per step however many substeps
//! run.

use renew_fixed::{Fine, Fixed};

use crate::joint::solver::Sym22;
use crate::manifold::Manifold;
use crate::math::{FZERO, Softness, V2, fclamp, fine, finv, pair_mut};
use crate::step_context::{SolverBody, StepContext};

#[derive(Clone, Copy, Debug, Default)]
struct ConstraintPoint {
    anchor_a: V2,
    anchor_b: V2,
    base_separation: Fine,
    relative_velocity: Fine,
    normal_impulse: Fine,
    tangent_impulse: Fine,
    total_normal_impulse: Fine,
    normal_mass: Fine,
    tangent_mass: Fine,
}

/// The inverse of a two-point normal block, when the block is far enough
/// from singular to solve as one: its condition number stays below a
/// thousand. Two points on nearly the same spot are left to the
/// point-by-point sweep.
fn block_inverse(k: &Sym22) -> Option<Sym22> {
    let a11 = i128::from(k.k11.to_bits());
    let a12 = i128::from(k.k12.to_bits());
    let a22 = i128::from(k.k22.to_bits());
    let det = a11
        .saturating_mul(a22)
        .saturating_sub(a12.saturating_mul(a12));
    if det <= 0 || a11.saturating_mul(a11) >= det.saturating_mul(1000) {
        return None;
    }
    // The columns of the inverse are the solutions for the unit vectors.
    let c1 = k.solve(V2::new(Fine::ONE, FZERO));
    let c2 = k.solve(V2::new(FZERO, Fine::ONE));
    Some(Sym22 {
        k11: c1.x,
        k12: c2.x,
        k22: c2.y,
    })
}

/// One touching contact prepared for the solver.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ContactConstraint {
    /// Index of the contact it was built from.
    pub contact: u32,
    slot_a: usize,
    slot_b: usize,
    normal: V2,
    friction: Fine,
    restitution: Fine,
    rolling_resistance: Fine,
    tangent_speed: Fine,
    rolling_mass: Fine,
    rolling_impulse: Fine,
    softness: Softness,
    points: [ConstraintPoint; 2],
    count: usize,
    /// The inverse normal block of a two-point manifold.
    block: Option<Sym22>,
}

/// The surface coefficients of a contact, already combined.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Surface {
    pub friction: Fixed,
    pub restitution: Fixed,
    /// Rolling resistance times the rolling radius, metres.
    pub rolling_resistance: Fixed,
    pub tangent_speed: Fixed,
}

impl ContactConstraint {
    /// Builds the constraint from a manifold whose anchors are relative to
    /// the centres of mass.
    pub fn prepare(
        contact: u32,
        manifold: &Manifold,
        surface: &Surface,
        slot_a: usize,
        slot_b: usize,
        bodies: &[SolverBody],
        ctx: &StepContext,
    ) -> Self {
        let a = &bodies[slot_a];
        let b = &bodies[slot_b];
        let (ma, ia, mb, ib) = (a.inv_mass, a.inv_inertia, b.inv_mass, b.inv_inertia);
        let softness = if ma == FZERO || mb == FZERO {
            ctx.static_softness
        } else {
            ctx.contact_softness
        };
        let normal = V2::from_vec2(manifold.normal);
        let tangent = V2::new(normal.y, -normal.x);
        let mut points = [ConstraintPoint::default(); 2];
        for (i, mp) in manifold.points().iter().enumerate() {
            let ra = V2::from_vec2(mp.anchor_a);
            let rb = V2::from_vec2(mp.anchor_b);
            let rna = ra.cross(normal);
            let rnb = rb.cross(normal);
            let rta = ra.cross(tangent);
            let rtb = rb.cross(tangent);
            let k_normal = ma + mb + ia * rna * rna + ib * rnb * rnb;
            let k_tangent = ma + mb + ia * rta * rta + ib * rtb * rtb;
            let vra = a.v + V2::cross_sv(a.w, ra);
            let vrb = b.v + V2::cross_sv(b.w, rb);
            let (normal_impulse, tangent_impulse) = if ctx.warm_starting {
                (mp.normal_impulse, mp.tangent_impulse)
            } else {
                (FZERO, FZERO)
            };
            points[i] = ConstraintPoint {
                anchor_a: ra,
                anchor_b: rb,
                base_separation: fine(mp.separation) - (rb - ra).dot(normal),
                relative_velocity: normal.dot(vrb - vra),
                normal_impulse,
                tangent_impulse,
                total_normal_impulse: FZERO,
                normal_mass: finv(k_normal),
                tangent_mass: finv(k_tangent),
            };
        }
        Self {
            contact,
            slot_a,
            slot_b,
            normal,
            friction: fine(surface.friction.max(Fixed::ZERO)),
            restitution: fine(surface.restitution.max(Fixed::ZERO)),
            rolling_resistance: fine(surface.rolling_resistance.max(Fixed::ZERO)),
            tangent_speed: fine(surface.tangent_speed),
            rolling_mass: finv(ia + ib),
            rolling_impulse: if ctx.warm_starting {
                manifold.rolling_impulse
            } else {
                FZERO
            },
            softness,
            points,
            count: manifold.count,
            block: if manifold.count == 2 {
                let (p0, p1) = (&points[0], &points[1]);
                let (rn_a0, rn_b0) = (p0.anchor_a.cross(normal), p0.anchor_b.cross(normal));
                let (rn_a1, rn_b1) = (p1.anchor_a.cross(normal), p1.anchor_b.cross(normal));
                block_inverse(&Sym22 {
                    k11: ma + mb + ia * rn_a0 * rn_a0 + ib * rn_b0 * rn_b0,
                    k12: ma + mb + ia * rn_a0 * rn_a1 + ib * rn_b0 * rn_b1,
                    k22: ma + mb + ia * rn_a1 * rn_a1 + ib * rn_b1 * rn_b1,
                })
            } else {
                None
            },
        }
    }

    fn bodies<'a>(&self, bodies: &'a mut [SolverBody]) -> (&'a mut SolverBody, &'a mut SolverBody) {
        pair_mut(bodies, self.slot_a, self.slot_b)
    }

    pub fn warm_start(&self, bodies: &mut [SolverBody]) {
        let normal = self.normal;
        let tangent = V2::new(normal.y, -normal.x);
        let (a, b) = self.bodies(bodies);
        for cp in &self.points[..self.count] {
            let p = normal * cp.normal_impulse + tangent * cp.tangent_impulse;
            a.w -= a.inv_inertia * cp.anchor_a.cross(p);
            a.v -= p * a.inv_mass;
            b.w += b.inv_inertia * cp.anchor_b.cross(p);
            b.v += p * b.inv_mass;
        }
        a.w -= a.inv_inertia * self.rolling_impulse;
        b.w += b.inv_inertia * self.rolling_impulse;
    }

    pub fn solve(&mut self, bodies: &mut [SolverBody], ctx: &StepContext, use_bias: bool) {
        let normal = self.normal;
        let tangent = V2::new(normal.y, -normal.x);
        let softness = self.softness;
        let count = self.count;
        let (a, b) = pair_mut(bodies, self.slot_a, self.slot_b);
        let (ma, ia, mb, ib) = (a.inv_mass, a.inv_inertia, b.inv_mass, b.inv_inertia);
        let dp = b.dp - a.dp;
        // Bias and softness per point, from the separation so far this step.
        let mut rows = [(FZERO, Fine::ONE, FZERO); 2];
        for (row, cp) in rows.iter_mut().zip(&self.points[..count]) {
            let d = dp + b.dq.rotate(cp.anchor_b) - a.dq.rotate(cp.anchor_a);
            let s = d.dot(normal) + cp.base_separation;
            *row = if s > FZERO {
                // Speculative: allow closing exactly the gap this substep.
                (s * fine(ctx.inv_h), Fine::ONE, FZERO)
            } else if use_bias {
                (
                    (softness.bias_rate * s).max(-ctx.max_bias_velocity),
                    softness.mass_scale,
                    softness.impulse_scale,
                )
            } else {
                (FZERO, Fine::ONE, FZERO)
            };
        }
        let mut total_normal = FZERO;
        // Two points sharing one softness are solved together, so a face
        // meeting a face at speed stops square instead of tipping onto
        // whichever corner the sweep visited first.
        let mut solved = false;
        if let Some(inv) = self
            .block
            .filter(|_| rows[0].1 == rows[1].1 && rows[0].2 == rows[1].2)
        {
            let (p0, p1) = (&self.points[0], &self.points[1]);
            let (ra0, rb0, ra1, rb1) = (p0.anchor_a, p0.anchor_b, p1.anchor_a, p1.anchor_b);
            {
                let vn0 = (b.v + V2::cross_sv(b.w, rb0) - a.v - V2::cross_sv(a.w, ra0)).dot(normal);
                let vn1 = (b.v + V2::cross_sv(b.w, rb1) - a.v - V2::cross_sv(a.w, ra1)).dot(normal);
                let (mass_scale, impulse_scale) = (rows[0].1, rows[0].2);
                let (b0, b1) = (vn0 + rows[0].0, vn1 + rows[1].0);
                let x = V2::new(inv.k11 * b0 + inv.k12 * b1, inv.k12 * b0 + inv.k22 * b1);
                let old = (p0.normal_impulse, p1.normal_impulse);
                let new0 = old.0 - mass_scale * x.x - impulse_scale * old.0;
                let new1 = old.1 - mass_scale * x.y - impulse_scale * old.1;
                if new0 >= FZERO && new1 >= FZERO {
                    let pa = normal * (new0 - old.0);
                    let pb = normal * (new1 - old.1);
                    a.v -= (pa + pb) * ma;
                    a.w -= ia * (ra0.cross(pa) + ra1.cross(pb));
                    b.v += (pa + pb) * mb;
                    b.w += ib * (rb0.cross(pa) + rb1.cross(pb));
                    self.points[0].normal_impulse = new0;
                    self.points[1].normal_impulse = new1;
                    total_normal = new0 + new1;
                    if !use_bias {
                        self.points[0].total_normal_impulse += new0;
                        self.points[1].total_normal_impulse += new1;
                    }
                    solved = true;
                }
            }
        }
        if !solved {
            for (cp, &(bias, mass_scale, impulse_scale)) in
                self.points[..count].iter_mut().zip(rows.iter())
            {
                let ra = cp.anchor_a;
                let rb = cp.anchor_b;
                let dv = b.v + V2::cross_sv(b.w, rb) - a.v - V2::cross_sv(a.w, ra);
                let vn = dv.dot(normal);
                let impulse = -(cp.normal_mass * mass_scale * (vn + bias))
                    - impulse_scale * cp.normal_impulse;
                let new_impulse = (cp.normal_impulse + impulse).max(FZERO);
                let applied = new_impulse - cp.normal_impulse;
                cp.normal_impulse = new_impulse;
                total_normal += new_impulse;
                if !use_bias {
                    cp.total_normal_impulse += new_impulse;
                }
                let p = normal * applied;
                a.v -= p * ma;
                a.w -= ia * ra.cross(p);
                b.v += p * mb;
                b.w += ib * rb.cross(p);
            }
        }
        let friction = self.friction;
        let tangent_speed = self.tangent_speed;
        for cp in &mut self.points[..count] {
            let ra = cp.anchor_a;
            let rb = cp.anchor_b;
            let dv = b.v + V2::cross_sv(b.w, rb) - a.v - V2::cross_sv(a.w, ra);
            let vt = dv.dot(tangent) - tangent_speed;
            let impulse = -(cp.tangent_mass * vt);
            let max_friction = friction * cp.normal_impulse;
            let new_impulse = fclamp(cp.tangent_impulse + impulse, -max_friction, max_friction);
            let applied = new_impulse - cp.tangent_impulse;
            cp.tangent_impulse = new_impulse;
            let p = tangent * applied;
            a.v -= p * ma;
            a.w -= ia * ra.cross(p);
            b.v += p * mb;
            b.w += ib * rb.cross(p);
        }
        if self.rolling_resistance > FZERO {
            let delta = -(self.rolling_mass * (b.w - a.w));
            let max_lambda = self.rolling_resistance * total_normal;
            let new_impulse = fclamp(self.rolling_impulse + delta, -max_lambda, max_lambda);
            let applied = new_impulse - self.rolling_impulse;
            self.rolling_impulse = new_impulse;
            a.w -= ia * applied;
            b.w += ib * applied;
        }
    }

    /// Adds the bounce to points that were approaching faster than the
    /// threshold and were pushed.
    pub fn restitution(&mut self, bodies: &mut [SolverBody], threshold: Fine) {
        if self.restitution == FZERO {
            return;
        }
        let normal = self.normal;
        let restitution = self.restitution;
        let count = self.count;
        let (a, b) = pair_mut(bodies, self.slot_a, self.slot_b);
        for cp in &mut self.points[..count] {
            if cp.relative_velocity > -threshold || cp.total_normal_impulse == FZERO {
                continue;
            }
            let ra = cp.anchor_a;
            let rb = cp.anchor_b;
            let dv = b.v + V2::cross_sv(b.w, rb) - a.v - V2::cross_sv(a.w, ra);
            let vn = dv.dot(normal);
            let impulse = -(cp.normal_mass * (vn + restitution * cp.relative_velocity));
            let new_impulse = (cp.normal_impulse + impulse).max(FZERO);
            let applied = new_impulse - cp.normal_impulse;
            cp.normal_impulse = new_impulse;
            cp.total_normal_impulse += applied;
            let p = normal * applied;
            a.v -= p * a.inv_mass;
            a.w -= a.inv_inertia * ra.cross(p);
            b.v += p * b.inv_mass;
            b.w += b.inv_inertia * rb.cross(p);
        }
    }

    /// Writes the impulses back to the manifold for warm starting and
    /// events.
    pub fn store(&self, manifold: &mut Manifold) {
        for i in 0..self.count.min(manifold.count) {
            let cp = &self.points[i];
            let mp = &mut manifold.points[i];
            mp.normal_impulse = cp.normal_impulse;
            mp.tangent_impulse = cp.tangent_impulse;
            mp.total_normal_impulse = cp.total_normal_impulse;
            mp.normal_velocity = cp.relative_velocity;
        }
        manifold.rolling_impulse = self.rolling_impulse;
    }
}
