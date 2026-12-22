//! The distance joint (the anchors kept at a length: rigidly, or by a
//! spring between a shortest and a longest length, with a motor along the
//! line) and the rope joint (slack below its length, rigid at it).

use renew_fixed::{Fine, Fixed};

use super::solver::{
    Current, Drive, Impulses, Linear, Prepared, Row, Velocities, equality_row, lower_row,
    motor_row, spring_softness, upper_row,
};
use super::{Motor, Spring};
use crate::math::{FZERO, V2, fine, finv};
use crate::step_context::{SolverBody, StepContext};

/// The shortest length a distance or rope joint holds: the linear slop.
pub(super) const MIN_LENGTH: Fixed = Fixed::from_ratio(1, 200);
/// The longest length a distance or rope joint holds, m.
pub(super) const MAX_LENGTH: Fixed = Fixed::from_int(100_000);

/// A length clamped to what the joint can hold.
fn clamp_length(length: Fixed) -> Fixed {
    length.clamp(MIN_LENGTH, MAX_LENGTH)
}

/// The axial effective mass along the line between the anchors at the
/// step start.
fn axial_mass(p: &Prepared) -> Fine {
    let d = p.delta_center + p.rb - p.ra;
    let axis = d.normalize_and_length().map_or(V2::ZERO, |(unit, _)| unit);
    let cra = p.ra.cross(axis);
    let crb = p.rb.cross(axis);
    finv(p.ma + p.mb + p.ia * cra * cra + p.ib * crb * crb)
}

/// A distance joint's effective mass and rows this step. Rigid without a
/// spring or with equal bounds; otherwise a spring, a motor and the bounds.
pub(super) fn prepare_distance(
    p: &mut Prepared,
    imp: &mut Impulses,
    length: Fixed,
    min_length: Fixed,
    max_length: Fixed,
    spring: Option<Spring>,
    motor: Option<Motor>,
    ctx: &StepContext,
) {
    p.axial_mass = axial_mass(p);
    let lower = clamp_length(min_length.min(max_length));
    let upper = clamp_length(max_length.max(min_length));
    p.length = fine(clamp_length(length).clamp(lower, upper));
    p.rigid = spring.is_none() || lower == upper;
    if p.rigid {
        // The rows below would only fight the rigid one; their impulses
        // are dropped by the caller.
        return;
    }
    imp.axial = FZERO;
    p.spring = spring_softness(spring, ctx.h);
    p.spring_target = p.length;
    p.motor = Drive::new(motor, ctx.h);
    p.limit = Some((fine(lower), fine(upper)));
}

/// A rope joint's effective mass and longest length this step.
pub(super) fn prepare_rope(p: &mut Prepared, max_length: Fixed) {
    p.axial_mass = axial_mass(p);
    p.length = fine(clamp_length(max_length));
    p.limit = Some((FZERO, p.length));
}

/// The anchors, the unit line from A's to B's, and its length.
fn line(p: &Prepared, a: &SolverBody, b: &SolverBody) -> (Current, V2, Fine) {
    let cur = Current::of(p, a, b);
    let (axis, length) = cur.d.normalize_and_length().unwrap_or((V2::ZERO, FZERO));
    (cur, axis, length)
}

/// Applies last step's impulses (both joints).
pub(super) fn warm_start(
    p: &Prepared,
    imp: &Impulses,
    a: &SolverBody,
    b: &SolverBody,
    vel: &mut Velocities,
) {
    let (cur, axis, _) = line(p, a, b);
    let axial = imp.axial + imp.spring + imp.motor + imp.lower - imp.upper;
    vel.apply_point(p, cur.ra, cur.rb, axis * axial);
}

/// One pass of a distance joint. Returns the current line direction.
pub(super) fn solve_distance(
    p: &Prepared,
    imp: &mut Impulses,
    a: &SolverBody,
    b: &SolverBody,
    vel: &mut Velocities,
    ctx: &StepContext,
    use_bias: bool,
) -> V2 {
    let (cur, axis, length) = line(p, a, b);
    let dof = Linear {
        p,
        axis,
        a1: cur.ra.cross(axis),
        a2: cur.rb.cross(axis),
    };
    let m = p.axial_mass;
    if p.rigid {
        let row = Row::joint(ctx, use_bias);
        equality_row(&dof, row, length - p.length, m, &mut imp.axial, vel);
        return axis;
    }
    if let Some(softness) = p.spring {
        let c = length - p.spring_target;
        equality_row(&dof, Row::soft(softness), c, m, &mut imp.spring, vel);
    }
    if let Some(drive) = p.motor {
        motor_row(&dof, drive, m, &mut imp.motor, vel);
    }
    if let Some((lower, upper)) = p.limit {
        lower_row(&dof, length - lower, m, ctx, use_bias, &mut imp.lower, vel);
        upper_row(&dof, upper - length, m, ctx, use_bias, &mut imp.upper, vel);
    }
    axis
}

/// One pass of a rope joint. Returns the current line direction.
pub(super) fn solve_rope(
    p: &Prepared,
    imp: &mut Impulses,
    a: &SolverBody,
    b: &SolverBody,
    vel: &mut Velocities,
    ctx: &StepContext,
    use_bias: bool,
) -> V2 {
    let (cur, axis, length) = line(p, a, b);
    let dof = Linear {
        p,
        axis,
        a1: cur.ra.cross(axis),
        a2: cur.rb.cross(axis),
    };
    upper_row(
        &dof,
        p.length - length,
        p.axial_mass,
        ctx,
        use_bias,
        &mut imp.upper,
        vel,
    );
    axis
}
