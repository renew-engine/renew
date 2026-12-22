//! The prismatic joint: B slides along an axis fixed in A without turning
//! relative to it, with an optional spring toward a target translation, a
//! motor, and translation limits along the axis.

use renew_fixed::{Fine, Fixed, Vec2};

use super::solver::{
    Current, Drive, Impulses, Linear, Prepared, Row, Sym22, Velocities, equality_row, limit_range,
    lower_row, motor_row, relative_angle, spring_softness, unit_axis, upper_row,
};
use super::{Limit, Motor, Spring};
use crate::math::{FONE, FZERO, V2, fine, finv};
use crate::step_context::{BodyFrame, SolverBody, StepContext};

/// The axis in world orientation, the axial effective mass, and the rows
/// in use this step.
pub(super) fn prepare(
    p: &mut Prepared,
    a: &BodyFrame,
    axis: Vec2,
    limit: Option<Limit>,
    motor: Option<Motor>,
    spring: Option<Spring>,
    target_translation: Fixed,
    ctx: &StepContext,
) {
    p.axis = a.rot.rotate(unit_axis(axis));
    let d = p.delta_center + p.rb - p.ra;
    let a1 = (d + p.ra).cross(p.axis);
    let a2 = p.rb.cross(p.axis);
    p.axial_mass = finv(p.ma + p.mb + p.ia * a1 * a1 + p.ib * a2 * a2);
    p.spring = spring_softness(spring, ctx.h);
    p.spring_target = fine(target_translation);
    p.motor = Drive::new(motor, ctx.h);
    p.limit = limit_range(limit);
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
        // A force on the axis acts at B's anchor; on A that is `d + ra`
        // from its centre.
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
    let axial = imp.spring + imp.motor + imp.lower - imp.upper;
    let (perp, angular) = (imp.linear.x, imp.linear.y);
    vel.apply(
        p,
        f.axis * axial + f.perp * perp,
        axial * f.a1 + perp * f.s1 + angular,
        axial * f.a2 + perp * f.s2 + angular,
    );
}

/// One pass: spring, motor and limits along the axis, then the block of
/// the row across it and the angular row. Returns the current axis.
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
    if let Some(drive) = p.motor {
        motor_row(&along, drive, p.axial_mass, &mut imp.motor, vel);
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

    // Across the axis and about it, solved together.
    let k22 = p.ia + p.ib;
    let k = Sym22 {
        k11: p.ma + p.mb + p.ia * f.s1 * f.s1 + p.ib * f.s2 * f.s2,
        k12: p.ia * f.s1 + p.ib * f.s2,
        // Neither body turns: the angular row is void, keep K invertible.
        k22: if k22 == FZERO { FONE } else { k22 },
    };
    let cdot = V2::new(
        f.perp.dot(vel.vb - vel.va) + f.s2 * vel.wb - f.s1 * vel.wa,
        vel.wb - vel.wa,
    );
    let c = V2::new(f.perp.dot(f.cur.d), relative_angle(p, a, b));
    let impulse = Row::joint(ctx, use_bias).impulse2(k, cdot, c, imp.linear);
    imp.linear += impulse;
    vel.apply(
        p,
        f.perp * impulse.x,
        impulse.x * f.s1 + impulse.y,
        impulse.x * f.s2 + impulse.y,
    );
    f.axis
}
