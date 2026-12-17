//! Optimal reciprocal collision avoidance (ORCA) in fixed point.
//!
//! Each nearby agent or wall contributes a half-plane of velocities that are
//! safe for a time horizon; a small linear program then picks the safe
//! velocity closest to the one the agent wants. When no velocity satisfies
//! every half-plane the program minimises the worst violation instead, so a
//! crowded agent still gets the least bad answer.

use renew_fixed::{Fixed, Vec2};

use crate::math::{div_or, normalize, sqrt};

/// Determinants at or below this are treated as "parallel".
const EPSILON: Fixed = Fixed::from_bits(8);

/// A half-plane of permitted velocities: everything to the left of the
/// directed line through `point` along `direction`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OrcaLine {
    /// A point on the boundary.
    pub point: Vec2,
    /// The boundary's direction, unit length.
    pub direction: Vec2,
}

/// The part of an agent that avoidance needs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OrcaAgent {
    /// Centre.
    pub position: Vec2,
    /// Current velocity, units per second.
    pub velocity: Vec2,
    /// Body radius.
    pub radius: Fixed,
}

fn unit_or_x(v: Vec2) -> Vec2 {
    normalize(v).unwrap_or(Vec2::X)
}

/// The half-plane that keeps `me` from colliding with `other` within
/// `time_horizon` seconds.
///
/// `share` is the fraction of the necessary velocity change `me` takes on:
/// one half when both agents avoid each other equally, one when the other
/// will not react at all. `dt` is the simulation step, used to separate
/// agents that already overlap within a single step. A horizon or step of
/// zero or less counts as one second.
#[must_use]
pub fn orca_agent_line(
    me: &OrcaAgent,
    other: &OrcaAgent,
    time_horizon: Fixed,
    dt: Fixed,
    share: Fixed,
) -> OrcaLine {
    // Work in the frame of the other agent: it stands still at `offset`, and
    // this agent moves with the relative velocity `velocity`. The two touch
    // at time t when |offset - velocity * t| equals the sum of the radii, so
    // the velocities that collide at exactly t are a disc centred offset / t
    // with radius reach / t. Over all t up to the horizon those discs sweep
    // a cone from the origin, closed at its near end by the disc for the
    // horizon itself: the velocity obstacle.
    let offset = other.position - me.position;
    let velocity = me.velocity - other.velocity;
    let reach = me.radius + other.radius;
    let apart_squared = offset.length_squared();

    // The least change of velocity that leaves the obstacle is the step to
    // the nearest point of its boundary; `outward` is the boundary's normal
    // there, pointing out.
    let (escape, outward) = if apart_squared > reach * reach {
        let rate = div_or(Fixed::ONE, time_horizon.max(Fixed::ZERO), Fixed::ONE);
        let from_cap = velocity - offset * rate;
        // The cone's half-angle a has sin a = reach / apart. The cap disc
        // shows the origin the arc whose normals lie within (90 deg - a) of
        // the direction back to the origin; the boundary nearest the
        // velocity is on that arc when the velocity, seen from the cap's
        // centre, lies in the same range of directions:
        //   from_cap . (-offset) >= |from_cap| * |offset| * sin a
        //                         = |from_cap| * reach.
        let back = -from_cap.dot(offset);
        let on_cap = back > Fixed::ZERO
            && back.wide_mul(back) >= (reach * reach).wide_mul(from_cap.length_squared());
        if on_cap {
            let normal = unit_or_x(from_cap);
            (normal * (reach * rate - from_cap.dot(normal)), normal)
        } else {
            // Otherwise it is on one of the two straight sides: the lines
            // through the origin that touch the disc at `offset`, which are
            // the direction to the other agent turned by the half-angle
            // either way. The velocity lies on the side the cross product
            // says; the normal is the side's direction turned a quarter
            // turn away from the cone.
            //
            // With `apart` the distance to the other agent and `leg` the
            // length of a tangent, cos a = leg / apart and sin a = reach /
            // apart; turning the unit direction offset / apart by a is then
            // turning `offset` by (leg, reach) and dividing by apart
            // squared, which needs one root and no normalising.
            let leg = sqrt(apart_squared - reach * reach);
            let left = offset.cross(velocity) > Fixed::ZERO;
            let raw = turned(offset, leg, if left { reach } else { -reach });
            let edge = Vec2::new(
                div_or(raw.x, apart_squared, Fixed::ZERO),
                div_or(raw.y, apart_squared, Fixed::ZERO),
            );
            let normal = if left {
                edge.perpendicular()
            } else {
                -edge.perpendicular()
            };
            (edge * velocity.dot(edge) - velocity, normal)
        }
    } else {
        // Already touching. There is no cone to speak of; get clear of the
        // disc of velocities that still overlap one step from now.
        let rate = div_or(Fixed::ONE, dt.max(Fixed::ZERO), Fixed::ONE);
        let from_cap = velocity - offset * rate;
        let normal = unit_or_x(from_cap);
        (normal * (reach * rate - from_cap.dot(normal)), normal)
    };
    // This agent takes its share of the escape; the permitted side of the
    // line is the side the normal points to, which is the left of a
    // direction a quarter turn clockwise from it.
    OrcaLine {
        point: me.velocity + escape * share,
        direction: Vec2::new(outward.y, -outward.x),
    }
}

/// `v` turned counter-clockwise by the angle with the given cosine and sine
/// (and scaled, when the two are a cosine and sine times a common factor).
fn turned(v: Vec2, cosine: Fixed, sine: Fixed) -> Vec2 {
    Vec2::new(v.x * cosine - v.y * sine, v.x * sine + v.y * cosine)
}

/// The half-plane that keeps `me` from reaching the wall segment `a..b`
/// within `time_horizon` seconds: its approach speed towards the nearest
/// point of the wall is limited to the gap divided by the horizon. An agent
/// already closer than its radius is asked to back out at the same rate.
///
/// Give `me` a radius of zero for a boundary that the agent's centre must
/// stay behind (the edge of a walkable area that already allows for the
/// agent's size).
///
/// Returns `None` when the half-plane cannot be told: the centre lies
/// exactly on an end of the segment, where either side of the corner may
/// be open, or on a segment without length. A horizon of zero or less
/// counts as one second.
#[must_use]
pub fn orca_segment_line(
    me: &OrcaAgent,
    a: Vec2,
    b: Vec2,
    time_horizon: Fixed,
) -> Option<OrcaLine> {
    let (nearest, t) = crate::math::closest_on_segment(me.position, a, b);
    segment_line_at(me, a, b, nearest, t, time_horizon)
}

/// [`orca_segment_line`] for a caller that already knows the segment's
/// nearest point to the agent and its parameter along the segment.
pub(crate) fn segment_line_at(
    me: &OrcaAgent,
    a: Vec2,
    b: Vec2,
    nearest: Vec2,
    t: Fixed,
    time_horizon: Fixed,
) -> Option<OrcaLine> {
    let offset = me.position - nearest;
    let normal = match normalize(offset) {
        Some(normal) => normal,
        // On the wall itself: the open side is the left of `a -> b`.
        None if t > Fixed::ZERO && t < Fixed::ONE => normalize(b - a)?.perpendicular(),
        None => return None,
    };
    let gap = offset.dot(normal) - me.radius;
    let rate = div_or(Fixed::ONE, time_horizon.max(Fixed::ZERO), Fixed::ONE);
    Some(OrcaLine {
        point: normal * -(gap * rate),
        direction: Vec2::new(normal.y, -normal.x),
    })
}

/// The best point on line `index` within the speed disc and the half-planes
/// before it, or `None` when that stretch of the line is empty.
fn solve_on_line(
    lines: &[OrcaLine],
    index: usize,
    radius: Fixed,
    wanted: Vec2,
    wanted_is_direction: bool,
) -> Option<Vec2> {
    let line = lines[index];
    let along = line.point.dot(line.direction);
    let discriminant = along * along + radius * radius - line.point.length_squared();
    if discriminant < Fixed::ZERO {
        // The line misses the speed disc entirely.
        return None;
    }
    let root = sqrt(discriminant);
    let mut low = -along - root;
    let mut high = -along + root;
    for other in &lines[..index] {
        let denominator = line.direction.cross(other.direction);
        let numerator = other.direction.cross(line.point - other.point);
        if denominator.abs() <= EPSILON {
            if numerator < Fixed::ZERO {
                return None;
            }
            continue;
        }
        let Some(t) = numerator.checked_div(denominator) else {
            continue;
        };
        if denominator >= Fixed::ZERO {
            high = high.min(t);
        } else {
            low = low.max(t);
        }
        if low > high {
            return None;
        }
    }
    let t = if wanted_is_direction {
        if wanted.dot(line.direction) > Fixed::ZERO {
            high
        } else {
            low
        }
    } else {
        (wanted - line.point).dot(line.direction).min(high).max(low)
    };
    Some(line.point + line.direction * t)
}

/// Satisfies the half-planes in order. Returns the number satisfied (all of
/// them on success) and the best velocity found so far.
fn solve_in_order(
    lines: &[OrcaLine],
    radius: Fixed,
    wanted: Vec2,
    wanted_is_direction: bool,
) -> (usize, Vec2) {
    let mut result = if wanted_is_direction {
        wanted * radius
    } else if wanted.length_squared_wide() > radius.wide_mul(radius) {
        unit_or_x(wanted) * radius
    } else {
        wanted
    };
    for (index, line) in lines.iter().enumerate() {
        if line.direction.cross(line.point - result) > Fixed::ZERO {
            match solve_on_line(lines, index, radius, wanted, wanted_is_direction) {
                Some(better) => result = better,
                None => return (index, result),
            }
        }
    }
    (lines.len(), result)
}

/// Picks the velocity closest to `preferred` that is no faster than
/// `max_speed` and lies in every half-plane of `lines`.
///
/// When that is impossible, the first `hard_lines` half-planes (walls) are
/// still honoured exactly and the largest violation of the others is made as
/// small as possible. `scratch` is working storage, reused between calls.
/// A negative `max_speed` counts as zero and `hard_lines` beyond the end of
/// `lines` as all of them.
#[must_use]
pub fn orca_solve(
    lines: &[OrcaLine],
    hard_lines: usize,
    max_speed: Fixed,
    preferred: Vec2,
    scratch: &mut Vec<OrcaLine>,
) -> Vec2 {
    let max_speed = max_speed.max(Fixed::ZERO);
    let (satisfied, mut result) = solve_in_order(lines, max_speed, preferred, false);
    if satisfied == lines.len() {
        return result;
    }
    let hard_lines = hard_lines.min(lines.len());
    let mut worst = Fixed::ZERO;
    for i in satisfied..lines.len() {
        let line = lines[i];
        if line.direction.cross(line.point - result) <= worst {
            continue;
        }
        // Velocities that violate line i no more than every earlier soft
        // line: one bisecting half-plane per earlier line.
        scratch.clear();
        scratch.extend_from_slice(&lines[..hard_lines]);
        for other in &lines[hard_lines..i.max(hard_lines)] {
            let determinant = line.direction.cross(other.direction);
            let point = if determinant.abs() <= EPSILON {
                if line.direction.dot(other.direction) > Fixed::ZERO {
                    continue;
                }
                (line.point + other.point) * Fixed::from_ratio(1, 2)
            } else {
                let t = div_or(
                    other.direction.cross(line.point - other.point),
                    determinant,
                    Fixed::ZERO,
                );
                line.point + line.direction * t
            };
            let Some(direction) = normalize(other.direction - line.direction) else {
                continue;
            };
            scratch.push(OrcaLine { point, direction });
        }
        let inward = Vec2::new(-line.direction.y, line.direction.x);
        let (done, candidate) = solve_in_order(scratch, max_speed, inward, true);
        // A failure here can only come from rounding; the earlier result is
        // already feasible for this sub-problem, so it stands.
        if done == scratch.len() {
            result = candidate;
        }
        worst = line.direction.cross(line.point - result);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn head_on_agents_choose_velocities_that_pass() {
        let a = OrcaAgent {
            position: Vec2::from_ints(0, 0),
            velocity: Vec2::from_ints(1, 0),
            radius: Fixed::from_ratio(1, 2),
        };
        let b = OrcaAgent {
            position: Vec2::new(Fixed::from_int(4), Fixed::from_ratio(1, 10)),
            velocity: Vec2::from_ints(-1, 0),
            radius: Fixed::from_ratio(1, 2),
        };
        let horizon = Fixed::from_int(4);
        let dt = Fixed::from_ratio(1, 60);
        let half = Fixed::from_ratio(1, 2);
        let mut scratch = Vec::new();
        let line_a = orca_agent_line(&a, &b, horizon, dt, half);
        let line_b = orca_agent_line(&b, &a, horizon, dt, half);
        let va = orca_solve(&[line_a], 0, Fixed::from_int(2), a.velocity, &mut scratch);
        let vb = orca_solve(&[line_b], 0, Fixed::from_int(2), b.velocity, &mut scratch);
        assert_ne!(va, a.velocity, "a head-on course must be changed");
        // Follow the chosen velocities for the horizon: never closer than
        // the two radii (less a rounding allowance).
        let mut closest = Fixed::MAX;
        for step in 0..=240 {
            let t = Fixed::from_ratio(step, 60);
            let gap = (a.position + va * t).distance(b.position + vb * t);
            closest = closest.min(gap);
        }
        assert!(
            closest > Fixed::from_ratio(99, 100),
            "closest approach {closest:?}"
        );
    }

    #[test]
    fn walls_bound_the_approach_speed() {
        let me = OrcaAgent {
            position: Vec2::from_ints(0, 1),
            velocity: Vec2::ZERO,
            radius: Fixed::from_ratio(1, 2),
        };
        let wall = orca_segment_line(
            &me,
            Vec2::from_ints(-5, 0),
            Vec2::from_ints(5, 0),
            Fixed::ONE,
        )
        .unwrap();
        let mut scratch = Vec::new();
        let v = orca_solve(
            &[wall],
            1,
            Fixed::from_int(3),
            Vec2::from_ints(1, -3),
            &mut scratch,
        );
        // Half a unit of clearance over a one second horizon.
        assert!(v.y >= Fixed::from_ratio(-1, 2) - Fixed::from_ratio(1, 1000));
        assert!(v.x > Fixed::ZERO);
    }
}
