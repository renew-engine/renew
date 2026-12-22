//! The target joint: pulls B's anchor toward a point in the world through
//! a spring with a capped force, and gently damps B's spin so a dragged
//! body does not whirl. Body A takes no part in the dynamics.

use renew_fixed::{Fixed, Vec2};

use super::Spring;
use super::solver::{Impulses, Prepared, Row, Sym22, Velocities, spring_softness};
use crate::math::{FZERO, Softness, V2, fine, finv};
use crate::step_context::{BodyFrame, SolverBody, StepContext};

/// The spin damper's frequency, Hz (a half).
const DAMPER_HERTZ: Fixed = Fixed::HALF;
/// The spin damper's damping ratio (a tenth).
const DAMPER_RATIO: Fixed = Fixed::from_ratio(1, 10);

/// B's offset from the target, the softness of the pull and the damper,
/// and the per-substep force cap.
pub(super) fn prepare(
    p: &mut Prepared,
    b: &BodyFrame,
    target: Vec2,
    spring: Spring,
    max_force: Fixed,
    ctx: &StepContext,
) {
    // Body A is only a handle: nothing acts on it.
    p.ma = FZERO;
    p.ia = FZERO;
    p.ra = V2::ZERO;
    p.delta_center = b.center - V2::from_vec2(target);
    p.linear_softness = spring_softness(Some(spring), ctx.h);
    p.angular_softness = Some(Softness::new(DAMPER_HERTZ, DAMPER_RATIO, ctx.h));
    p.angular_mass = finv(p.ib);
    p.max_force = fine(max_force.max(Fixed::ZERO)).scale(ctx.h);
}

/// Applies last step's impulses to B.
pub(super) fn warm_start(p: &Prepared, imp: &Impulses, b: &SolverBody, vel: &mut Velocities) {
    let rb = b.dq.rotate(p.rb);
    vel.vb += imp.linear * p.mb;
    vel.wb += p.ib * (rb.cross(imp.linear) + imp.angular);
}

/// One pass: the spin damper, then the pull, clamped to the force cap.
pub(super) fn solve(
    p: &Prepared,
    imp: &mut Impulses,
    b: &SolverBody,
    vel: &mut Velocities,
    ctx: &StepContext,
    use_bias: bool,
) {
    if let Some(damper) = p.angular_softness {
        let impulse =
            damper.mass_scale * -(vel.wb * p.angular_mass) - damper.impulse_scale * imp.angular;
        imp.angular += impulse;
        vel.wb += p.ib * impulse;
    }

    let rb = b.dq.rotate(p.rb);
    let cdot = vel.vb + V2::cross_sv(vel.wb, rb);
    let separation = b.dp + rb + p.delta_center;
    let row = Row::soft_or_joint(p.linear_softness, ctx, use_bias);
    let k = Sym22::point(p, V2::ZERO, rb);
    let old = imp.linear;
    let mut total = old + row.impulse2(k, cdot, separation, old);
    if let Some((direction, length)) = total.normalize_and_length() {
        if length > p.max_force {
            total = direction * p.max_force;
        }
    }
    imp.linear = total;
    let impulse = total - old;
    vel.vb += impulse * p.mb;
    vel.wb += p.ib * rb.cross(impulse);
}
