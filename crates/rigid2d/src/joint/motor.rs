//! The motor joint: drives B toward a position and angle relative to A
//! with a capped force and torque, aiming to close a fraction of the
//! remaining offset every substep. Nothing is rigid: the caps decide how
//! hard it pushes.

use renew_fixed::{Fixed, Vec2};

use super::solver::{Current, Impulses, Prepared, Sym22, Velocities, relative_angle, unwind};
use crate::math::{FONE, FZERO, V2, fclamp, fine, finv};
use crate::step_context::{BodyFrame, SolverBody, StepContext};

/// The offsets in world orientation, the angular effective mass and the
/// per-substep caps.
pub(super) fn prepare(
    p: &mut Prepared,
    a: &BodyFrame,
    linear_offset: Vec2,
    angular_offset: Fixed,
    max_force: Fixed,
    max_torque: Fixed,
    correction_factor: Fixed,
    ctx: &StepContext,
) {
    p.axis = a.rot.rotate(V2::from_vec2(linear_offset));
    p.delta_angle = unwind(p.delta_angle - fine(angular_offset));
    p.angular_mass = finv(p.ia + p.ib);
    p.max_force = fine(max_force.max(Fixed::ZERO)).scale(ctx.h);
    p.max_torque = fine(max_torque.max(Fixed::ZERO)).scale(ctx.h);
    p.correction = fclamp(fine(correction_factor), FZERO, FONE).scale(ctx.inv_h);
}

/// One pass: the angular row, then the linear block, each driven toward
/// zero offset and clamped to its cap. The same in both passes: the
/// correction is the drive, not a position fix-up.
pub(super) fn solve(
    p: &Prepared,
    imp: &mut Impulses,
    a: &SolverBody,
    b: &SolverBody,
    vel: &mut Velocities,
) {
    let c = relative_angle(p, a, b);
    let impulse = -(p.angular_mass * (vel.wb - vel.wa + p.correction * c));
    let old = imp.angular;
    imp.angular = fclamp(old + impulse, -p.max_torque, p.max_torque);
    vel.apply_angular(p, imp.angular - old);

    let cur = Current::of(p, a, b);
    let offset = cur.d - a.dq.rotate(p.axis);
    let k = Sym22::point(p, cur.ra, cur.rb);
    let x = k.solve(vel.relative(cur.ra, cur.rb) + offset * p.correction);
    let old = imp.linear;
    let mut total = old - x;
    if let Some((direction, length)) = total.normalize_and_length() {
        if length > p.max_force {
            total = direction * p.max_force;
        }
    }
    imp.linear = total;
    vel.apply_point(p, cur.ra, cur.rb, total - old);
}
