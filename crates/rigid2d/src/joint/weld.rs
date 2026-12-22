//! The weld joint: B held at a fixed position and angle relative to A,
//! rigidly or through a linear and an angular spring.

use super::Spring;
use super::solver::{
    Angular, Current, Impulses, Prepared, Row, Sym22, Velocities, equality_row, relative_angle,
    spring_softness,
};
use crate::math::finv;
use crate::step_context::{SolverBody, StepContext};

/// The angular effective mass and the softness of both parts.
pub(super) fn prepare(
    p: &mut Prepared,
    linear: Option<Spring>,
    angular: Option<Spring>,
    ctx: &StepContext,
) {
    p.angular_mass = finv(p.ia + p.ib);
    p.linear_softness = spring_softness(linear, ctx.h);
    p.angular_softness = spring_softness(angular, ctx.h);
}

/// Applies last step's impulses (weld and motor joints).
pub(super) fn warm_start(
    p: &Prepared,
    imp: &Impulses,
    a: &SolverBody,
    b: &SolverBody,
    vel: &mut Velocities,
) {
    let ra = a.dq.rotate(p.ra);
    let rb = b.dq.rotate(p.rb);
    vel.apply(
        p,
        imp.linear,
        ra.cross(imp.linear) + imp.angular,
        rb.cross(imp.linear) + imp.angular,
    );
}

/// One pass: the angular row, then the point block.
pub(super) fn solve(
    p: &Prepared,
    imp: &mut Impulses,
    a: &SolverBody,
    b: &SolverBody,
    vel: &mut Velocities,
    ctx: &StepContext,
    use_bias: bool,
) {
    let row = Row::soft_or_joint(p.angular_softness, ctx, use_bias);
    let c = relative_angle(p, a, b);
    equality_row(&Angular(p), row, c, p.angular_mass, &mut imp.angular, vel);

    let cur = Current::of(p, a, b);
    let row = Row::soft_or_joint(p.linear_softness, ctx, use_bias);
    let k = Sym22::point(p, cur.ra, cur.rb);
    let impulse = row.impulse2(k, vel.relative(cur.ra, cur.rb), cur.d, imp.linear);
    imp.linear += impulse;
    vel.apply_point(p, cur.ra, cur.rb, impulse);
}
