//! The revolute joint: the two anchors held together, with an optional
//! spring toward a target angle, a motor, and angle limits about the
//! shared point.

use renew_fixed::{Fine, Fixed};

use super::solver::{
    Angular, Current, Drive, Impulses, Prepared, Row, Sym22, Velocities, equality_row, limit_range,
    lower_row, motor_row, relative_angle, spring_softness, unwind, upper_row,
};
use super::{Limit, Motor, Spring};
use crate::math::{FZERO, fclamp, fine, finv, tau};
use crate::step_context::{SolverBody, StepContext};

/// Effective masses and the rows in use this step.
pub(super) fn prepare(
    p: &mut Prepared,
    limit: Option<Limit>,
    motor: Option<Motor>,
    spring: Option<Spring>,
    target_angle: Fixed,
    ctx: &StepContext,
) {
    p.axial_mass = finv(p.ia + p.ib);
    if p.ia + p.ib == FZERO {
        // Neither body can turn: only the point constraint is meaningful.
        return;
    }
    p.spring = spring_softness(spring, ctx.h);
    p.spring_target = fine(target_angle);
    p.motor = Drive::new(motor, ctx.h);
    let pi = Fine::from_bits(tau().to_bits() / 2);
    p.limit = limit_range(limit).map(|(lo, hi)| (fclamp(lo, -pi, pi), fclamp(hi, -pi, pi)));
}

/// Applies last step's impulses.
pub(super) fn warm_start(
    p: &Prepared,
    imp: &Impulses,
    a: &SolverBody,
    b: &SolverBody,
    vel: &mut Velocities,
) {
    let ra = a.dq.rotate(p.ra);
    let rb = b.dq.rotate(p.rb);
    let axial = imp.spring + imp.motor + imp.lower - imp.upper;
    vel.apply(
        p,
        imp.linear,
        ra.cross(imp.linear) + axial,
        rb.cross(imp.linear) + axial,
    );
}

/// One pass: spring, motor, limits, then the point constraint.
pub(super) fn solve(
    p: &Prepared,
    imp: &mut Impulses,
    a: &SolverBody,
    b: &SolverBody,
    vel: &mut Velocities,
    ctx: &StepContext,
    use_bias: bool,
) {
    let angle = relative_angle(p, a, b);
    let spin = Angular(p);
    if let Some(softness) = p.spring {
        let c = unwind(angle - p.spring_target);
        equality_row(
            &spin,
            Row::soft(softness),
            c,
            p.axial_mass,
            &mut imp.spring,
            vel,
        );
    }
    if let Some(drive) = p.motor {
        motor_row(&spin, drive, p.axial_mass, &mut imp.motor, vel);
    }
    if let Some((lower, upper)) = p.limit {
        lower_row(
            &spin,
            angle - lower,
            p.axial_mass,
            ctx,
            use_bias,
            &mut imp.lower,
            vel,
        );
        upper_row(
            &spin,
            upper - angle,
            p.axial_mass,
            ctx,
            use_bias,
            &mut imp.upper,
            vel,
        );
    }

    let cur = Current::of(p, a, b);
    let k = Sym22::point(p, cur.ra, cur.rb);
    let cdot = vel.relative(cur.ra, cur.rb);
    let impulse = Row::joint(ctx, use_bias).impulse2(k, cdot, cur.d, imp.linear);
    imp.linear += impulse;
    vel.apply_point(p, cur.ra, cur.rb, impulse);
}
