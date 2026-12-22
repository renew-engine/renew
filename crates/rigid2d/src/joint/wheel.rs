//! The wheel joint: B's anchor stays on a line fixed in A, sprung and
//! limited along it, while B turns freely; the motor drives B's spin.

use renew_fixed::{Fine, Vec2};

use super::solver::{
    Angular, Current, Drive, Impulses, Linear, Prepared, Row, Velocities, equality_row,
    limit_range, lower_row, motor_row, spring_softness, unit_axis, upper_row,
};
use super::{Limit, Motor, Spring};
use crate::math::{FZERO, V2, finv};
use crate::step_context::{BodyFrame, SolverBody, StepContext};

/// The axis in world orientation, the effective masses, and the rows in
/// use this step.
pub(super) fn prepare(
    p: &mut Prepared,
    a: &BodyFrame,
    axis: Vec2,
    spring: Option<Spring>,
    limit: Option<Limit>,
    motor: Option<Motor>,
    ctx: &StepContext,
) {
    p.axis = a.rot.rotate(unit_axis(axis));
    let perp = p.axis.perp();
    let arm = p.delta_center + p.rb;
    let s1 = arm.cross(perp);
    let s2 = p.rb.cross(perp);
    p.perp_mass = finv(p.ma + p.mb + p.ia * s1 * s1 + p.ib * s2 * s2);
    let a1 = arm.cross(p.axis);
    let a2 = p.rb.cross(p.axis);
    p.axial_mass = finv(p.ma + p.mb + p.ia * a1 * a1 + p.ib * a2 * a2);
    p.angular_mass = finv(p.ia + p.ib);
    p.spring = spring_softness(spring, ctx.h);
    p.spring_target = FZERO;
    p.limit = limit_range(limit);
    if p.ia + p.ib > FZERO {
        p.motor = Drive::new(motor, ctx.h);
    }
}

/// The axis and lever arms at the current substep.
struct Frame {
    cur: Current,
    axis: V2,
    perp: V2,
    a1: Fine,
    a2: Fine,
    s1: Fine,
    s2: Fine,
}

impl Frame {
    fn of(p: &Prepared, a: &SolverBody, b: &SolverBody) -> Self {
        let cur = Current::of(p, a, b);
        let axis = a.dq.rotate(p.axis);
        let perp = axis.perp();
        let arm = cur.d + cur.ra;
        Self {
            a1: arm.cross(axis),
            a2: cur.rb.cross(axis),
            s1: arm.cross(perp),
            s2: cur.rb.cross(perp),
            cur,
            axis,
            perp,
        }
    }
}

/// Applies last step's impulses.
pub(super) fn warm_start(
    p: &Prepared,
    imp: &Impulses,
    a: &SolverBody,
    b: &SolverBody,
    vel: &mut Velocities,
) {
    let f = Frame::of(p, a, b);
    let axial = imp.spring + imp.lower - imp.upper;
    let across = imp.axial;
    vel.apply(
        p,
        f.axis * axial + f.perp * across,
        axial * f.a1 + across * f.s1 + imp.motor,
        axial * f.a2 + across * f.s2 + imp.motor,
    );
}

/// One pass: motor, spring, limits, then the row that keeps B's anchor on
/// the line. Returns the current axis.
pub(super) fn solve(
    p: &Prepared,
    imp: &mut Impulses,
    a: &SolverBody,
    b: &SolverBody,
    vel: &mut Velocities,
    ctx: &StepContext,
    use_bias: bool,
) -> V2 {
    let f = Frame::of(p, a, b);
    if let Some(drive) = p.motor {
        motor_row(&Angular(p), drive, p.angular_mass, &mut imp.motor, vel);
    }
    let translation = f.axis.dot(f.cur.d);
    let along = Linear {
        p,
        axis: f.axis,
        a1: f.a1,
        a2: f.a2,
    };
    if let Some(softness) = p.spring {
        let c = translation - p.spring_target;
        equality_row(
            &along,
            Row::soft(softness),
            c,
            p.axial_mass,
            &mut imp.spring,
            vel,
        );
    }
    if let Some((lower, upper)) = p.limit {
        let m = p.axial_mass;
        lower_row(
            &along,
            translation - lower,
            m,
            ctx,
            use_bias,
            &mut imp.lower,
            vel,
        );
        upper_row(
            &along,
            upper - translation,
            m,
            ctx,
            use_bias,
            &mut imp.upper,
            vel,
        );
    }
    let across = Linear {
        p,
        axis: f.perp,
        a1: f.s1,
        a2: f.s2,
    };
    let c = f.perp.dot(f.cur.d);
    let row = Row::joint(ctx, use_bias);
    equality_row(&across, row, c, p.perp_mass, &mut imp.axial, vel);
    f.axis
}
