//! What every joint solver shares: the values `prepare` records for the
//! substeps, the accumulated impulses, one scalar row of the soft step, and
//! a symmetric 2×2 solve.
//!
//! Every joint follows the soft step. `prepare` runs once per step with the
//! poses at its start; then each substep warm-starts with the accumulated
//! impulses, solves with position feedback (`use_bias`), and after the
//! positions are integrated solves again without it (the relax pass). The
//! current error of a constraint is rebuilt from the step-start anchors and
//! the bodies' deltas since the step began, so no pose is read mid-step.

use renew_fixed::{Digest, Fine, Fixed, Vec2};

use super::{Limit, Motor, Spring};
use crate::math::{FONE, FZERO, Softness, V2, fclamp, fine, sat64, tau};
use crate::step_context::{SolverBody, StepContext};

/// Which constraint a joint's solver state belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Tag {
    Revolute,
    Prismatic,
    Distance,
    Weld,
    Wheel,
    Motor,
    Target,
    Rope,
}

impl Tag {
    /// A stable code for digests.
    pub(super) const fn code(self) -> u8 {
        match self {
            Self::Revolute => 0,
            Self::Prismatic => 1,
            Self::Distance => 2,
            Self::Weld => 3,
            Self::Wheel => 4,
            Self::Motor => 5,
            Self::Target => 6,
            Self::Rope => 7,
        }
    }
}

/// A motor row: the speed it drives toward and the largest impulse it may
/// apply in one substep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Drive {
    /// Target speed, rad/s or m/s.
    pub speed: Fine,
    /// Largest accumulated impulse per substep, N·m·s or N·s.
    pub max_impulse: Fine,
}

impl Drive {
    /// The row of `motor` over a substep `h`; a negative force cap is zero.
    pub(super) fn new(motor: Option<Motor>, h: Fixed) -> Option<Self> {
        motor.map(|m| Self {
            speed: fine(m.speed),
            max_impulse: fine(m.max_force.max(Fixed::ZERO)).scale(h),
        })
    }
}

/// The soft-constraint coefficients of a spring over a substep `h`, or
/// `None` when it has no stiffness (a zero-hertz spring exerts no force).
pub(super) fn spring_softness(spring: Option<Spring>, h: Fixed) -> Option<Softness> {
    spring
        .filter(|s| s.hertz > Fixed::ZERO)
        .map(|s| Softness::new(s.hertz, s.damping_ratio, h))
}

/// A limit as an ordered `(lower, upper)` pair.
pub(super) fn limit_range(limit: Option<Limit>) -> Option<(Fine, Fine)> {
    limit.map(|l| (fine(l.lower.min(l.upper)), fine(l.lower.max(l.upper))))
}

/// A direction given in a body's frame as a unit vector, at `Fine`
/// precision; +X when it has no length.
pub(super) fn unit_axis(direction: Vec2) -> V2 {
    V2::from_vec2(direction)
        .normalize_and_length()
        .map_or(V2::new(FONE, FZERO), |(unit, _)| unit)
}

/// An angle in radians wrapped into `[−π, π]`.
pub(super) fn unwind(angle: Fine) -> Fine {
    let turn = i128::from(tau().to_bits());
    let half = turn / 2;
    let raw = i128::from(angle.to_bits());
    if (-half..=half).contains(&raw) {
        return angle;
    }
    Fine::from_bits(sat64((raw + half).rem_euclid(turn) - half))
}

/// What `prepare` records for the substeps of one step.
///
/// Rebuilt every step from the poses at its start, so nothing in it carries
/// into the next step. Fields a joint kind does not use stay at their
/// defaults.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Prepared {
    /// The constraint these values were prepared for.
    pub tag: Tag,
    /// Solver slot of body A.
    pub slot_a: usize,
    /// Solver slot of body B.
    pub slot_b: usize,
    /// Inverse mass of A, 1/kg (zero when immovable).
    pub ma: Fine,
    /// Inverse inertia of A, 1/(kg·m²).
    pub ia: Fine,
    /// Inverse mass of B, 1/kg.
    pub mb: Fine,
    /// Inverse inertia of B, 1/(kg·m²).
    pub ib: Fine,
    /// A's anchor relative to its centre of mass, world orientation, m.
    pub ra: V2,
    /// B's anchor relative to its centre of mass, world orientation, m.
    pub rb: V2,
    /// B's centre minus A's centre (a target joint: minus the target), m.
    pub delta_center: V2,
    /// B's angle minus A's minus the reference angle (a motor joint: also
    /// minus the angular offset), radians.
    pub delta_angle: Fine,
    /// Prismatic and wheel: the unit axis in world orientation. Motor joint:
    /// the linear offset in world orientation, m.
    pub axis: V2,
    /// Effective mass along the axis (or of the angular rows), kg or kg·m².
    pub axial_mass: Fine,
    /// Wheel: effective mass across the axis, kg.
    pub perp_mass: Fine,
    /// Effective mass of the angular rows, kg·m².
    pub angular_mass: Fine,
    /// The spring row, if any.
    pub spring: Option<Softness>,
    /// The value the spring pulls toward, radians or m.
    pub spring_target: Fine,
    /// The motor row, if any.
    pub motor: Option<Drive>,
    /// Lower and upper limit, radians or m.
    pub limit: Option<(Fine, Fine)>,
    /// Weld and target joints: the linear softness; `None` is rigid.
    pub linear_softness: Option<Softness>,
    /// Weld joints: the angular softness; target joints: the angular damper.
    pub angular_softness: Option<Softness>,
    /// Motor and target joints: the largest linear impulse per substep, N·s.
    pub max_force: Fine,
    /// Motor joints: the largest angular impulse per substep, N·m·s.
    pub max_torque: Fine,
    /// Motor joints: the correction factor over the substep, 1/s.
    pub correction: Fine,
    /// Distance joints: the rest length; rope joints: the longest length, m.
    pub length: Fine,
    /// Distance joints: held rigidly at `length`.
    pub rigid: bool,
}

impl Prepared {
    /// Nothing prepared: both slots the same, so warm start and solve skip.
    pub(super) const EMPTY: Self = Self {
        tag: Tag::Revolute,
        slot_a: 0,
        slot_b: 0,
        ma: FZERO,
        ia: FZERO,
        mb: FZERO,
        ib: FZERO,
        ra: V2::ZERO,
        rb: V2::ZERO,
        delta_center: V2::ZERO,
        delta_angle: FZERO,
        axis: V2::ZERO,
        axial_mass: FZERO,
        perp_mass: FZERO,
        angular_mass: FZERO,
        spring: None,
        spring_target: FZERO,
        motor: None,
        limit: None,
        linear_softness: None,
        angular_softness: None,
        max_force: FZERO,
        max_torque: FZERO,
        correction: FZERO,
        length: FZERO,
        rigid: false,
    };
}

/// Accumulated impulses, carried from substep to substep and from step to
/// step for warm starting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct Impulses {
    /// The point (revolute, weld, motor, target) impulse, N·s; prismatic:
    /// the impulse across the axis (N·s) and about it (N·m·s).
    pub linear: V2,
    /// Weld, motor and target joints: the angular impulse, N·m·s.
    pub angular: Fine,
    /// Rigid distance row, or the wheel's row across its axis, N·s.
    pub axial: Fine,
    /// The spring row.
    pub spring: Fine,
    /// The motor row.
    pub motor: Fine,
    /// The lower limit row (never negative).
    pub lower: Fine,
    /// The upper limit row (never negative).
    pub upper: Fine,
}

impl Impulses {
    /// Folds every impulse into a digest.
    pub(super) fn digest(&self, d: &mut Digest) {
        d.write_fine(self.linear.x);
        d.write_fine(self.linear.y);
        d.write_fine(self.angular);
        d.write_fine(self.axial);
        d.write_fine(self.spring);
        d.write_fine(self.motor);
        d.write_fine(self.lower);
        d.write_fine(self.upper);
    }
}

/// The velocities of a joint's two bodies while its rows are solved.
#[derive(Clone, Copy, Debug)]
pub(super) struct Velocities {
    /// Linear velocity of A, m/s.
    pub va: V2,
    /// Angular velocity of A, rad/s.
    pub wa: Fine,
    /// Linear velocity of B, m/s.
    pub vb: V2,
    /// Angular velocity of B, rad/s.
    pub wb: Fine,
}

impl Velocities {
    /// The velocities of two bodies.
    pub(super) fn of(a: &SolverBody, b: &SolverBody) -> Self {
        Self {
            va: a.v,
            wa: a.w,
            vb: b.v,
            wb: b.w,
        }
    }

    /// A linear impulse on B (and its opposite on A), with the angular
    /// impulses it carries: `la` taken from A, `lb` given to B.
    #[inline]
    pub(super) fn apply(&mut self, p: &Prepared, linear: V2, la: Fine, lb: Fine) {
        self.va -= linear * p.ma;
        self.wa -= p.ia * la;
        self.vb += linear * p.mb;
        self.wb += p.ib * lb;
    }

    /// An impulse on B at `rb` and its opposite on A at `ra`.
    #[inline]
    pub(super) fn apply_point(&mut self, p: &Prepared, ra: V2, rb: V2, impulse: V2) {
        self.apply(p, impulse, ra.cross(impulse), rb.cross(impulse));
    }

    /// An angular impulse on B and its opposite on A.
    #[inline]
    pub(super) fn apply_angular(&mut self, p: &Prepared, impulse: Fine) {
        self.wa -= p.ia * impulse;
        self.wb += p.ib * impulse;
    }

    /// The velocity of B's anchor relative to A's.
    #[inline]
    pub(super) fn relative(&self, ra: V2, rb: V2) -> V2 {
        (self.vb + V2::cross_sv(self.wb, rb)) - (self.va + V2::cross_sv(self.wa, ra))
    }
}

/// The anchors at the current substep and the vector between them.
#[derive(Clone, Copy, Debug)]
pub(super) struct Current {
    /// A's anchor relative to its centre of mass, m.
    pub ra: V2,
    /// B's anchor relative to its centre of mass, m.
    pub rb: V2,
    /// From A's anchor to B's, m.
    pub d: V2,
}

impl Current {
    /// The anchors after the bodies' motion since the step began.
    pub(super) fn of(p: &Prepared, a: &SolverBody, b: &SolverBody) -> Self {
        let ra = a.dq.rotate(p.ra);
        let rb = b.dq.rotate(p.rb);
        Self {
            ra,
            rb,
            d: (b.dp - a.dp) + p.delta_center + (rb - ra),
        }
    }
}

/// B's angle relative to A's at the current substep, less the reference,
/// radians in `[−π, π]`.
pub(super) fn relative_angle(p: &Prepared, a: &SolverBody, b: &SolverBody) -> Fine {
    unwind(p.delta_angle + (b.da - a.da))
}

/// The coefficients of one row in one pass: the fraction of the position
/// error fed back per second, and how much of the rigid response and of
/// the accumulated impulse survive.
#[derive(Clone, Copy, Debug)]
pub(super) struct Row {
    rate: Fine,
    mass_scale: Fine,
    impulse_scale: Fine,
}

impl Row {
    /// Full response, no position feedback.
    const RIGID: Self = Self {
        rate: FZERO,
        mass_scale: FONE,
        impulse_scale: FZERO,
    };

    /// A spring's row: applied the same in both passes.
    pub(super) fn soft(softness: Softness) -> Self {
        Self {
            rate: softness.bias_rate,
            mass_scale: softness.mass_scale,
            impulse_scale: softness.impulse_scale,
        }
    }

    /// A rigid row: the joint softness with position feedback, plain
    /// rigid in the relax pass.
    pub(super) fn joint(ctx: &StepContext, use_bias: bool) -> Self {
        if use_bias {
            Self::soft(ctx.joint_softness)
        } else {
            Self::RIGID
        }
    }

    /// A spring when one is given, a rigid row otherwise.
    pub(super) fn soft_or_joint(
        softness: Option<Softness>,
        ctx: &StepContext,
        use_bias: bool,
    ) -> Self {
        softness.map_or_else(|| Self::joint(ctx, use_bias), Self::soft)
    }

    /// A one-sided row with error `c` (positive while satisfied): while
    /// there is a gap it only removes the speed that would close it within
    /// the substep (speculative). Once closed it is rigid in both passes,
    /// pushing back out at the joint softness's rate: a soft limit row lets
    /// part of a strong motor's push through every substep, and the motor
    /// wins.
    pub(super) fn limit(ctx: &StepContext, use_bias: bool, c: Fine) -> Self {
        if c > FZERO {
            Self {
                rate: fine(ctx.inv_h),
                ..Self::RIGID
            }
        } else if use_bias {
            Self {
                rate: ctx.joint_softness.bias_rate,
                ..Self::RIGID
            }
        } else {
            Self::RIGID
        }
    }

    /// The impulse of a scalar row with effective mass `mass`, speed
    /// `cdot`, error `c` and accumulated impulse `accumulated`.
    #[inline]
    pub(super) fn impulse(self, mass: Fine, cdot: Fine, c: Fine, accumulated: Fine) -> Fine {
        -(self.mass_scale * mass * (cdot + self.rate * c)) - self.impulse_scale * accumulated
    }

    /// The impulse of a two-row block with effective-mass matrix `k`.
    #[inline]
    pub(super) fn impulse2(self, k: Sym22, cdot: V2, c: V2, accumulated: V2) -> V2 {
        let x = k.solve(cdot + c * self.rate);
        V2::new(
            -(self.mass_scale * x.x) - self.impulse_scale * accumulated.x,
            -(self.mass_scale * x.y) - self.impulse_scale * accumulated.y,
        )
    }
}

/// One scalar degree of freedom between the two bodies: how fast it
/// changes, and how an impulse along it moves them.
pub(super) trait Dof {
    /// The rate of change of the constrained value.
    fn rate(&self, vel: &Velocities) -> Fine;
    /// Applies `impulse` along the degree of freedom.
    fn apply(&self, vel: &mut Velocities, impulse: Fine);
}

/// The relative rotation of B to A.
pub(super) struct Angular<'a>(pub &'a Prepared);

impl Dof for Angular<'_> {
    #[inline]
    fn rate(&self, vel: &Velocities) -> Fine {
        vel.wb - vel.wa
    }

    #[inline]
    fn apply(&self, vel: &mut Velocities, impulse: Fine) {
        vel.apply_angular(self.0, impulse);
    }
}

/// Relative motion along a unit `axis`; `a1` and `a2` are the lever arms
/// (moment arm × axis) at which a force along it acts on A and on B.
pub(super) struct Linear<'a> {
    pub p: &'a Prepared,
    pub axis: V2,
    pub a1: Fine,
    pub a2: Fine,
}

impl Dof for Linear<'_> {
    #[inline]
    fn rate(&self, vel: &Velocities) -> Fine {
        self.axis.dot(vel.vb - vel.va) + self.a2 * vel.wb - self.a1 * vel.wa
    }

    #[inline]
    fn apply(&self, vel: &mut Velocities, impulse: Fine) {
        vel.apply(
            self.p,
            self.axis * impulse,
            self.a1 * impulse,
            self.a2 * impulse,
        );
    }
}

/// An equality row (a spring, or a rigid row): accumulates without bound.
pub(super) fn equality_row<D: Dof>(
    dof: &D,
    row: Row,
    c: Fine,
    mass: Fine,
    accumulated: &mut Fine,
    vel: &mut Velocities,
) {
    let impulse = row.impulse(mass, dof.rate(vel), c, *accumulated);
    *accumulated += impulse;
    dof.apply(vel, impulse);
}

/// A motor row: drives the rate toward the motor speed with an accumulated
/// impulse no larger than the motor's cap.
pub(super) fn motor_row<D: Dof>(
    dof: &D,
    drive: Drive,
    mass: Fine,
    accumulated: &mut Fine,
    vel: &mut Velocities,
) {
    let impulse = mass * (drive.speed - dof.rate(vel));
    let old = *accumulated;
    *accumulated = fclamp(old + impulse, -drive.max_impulse, drive.max_impulse);
    dof.apply(vel, *accumulated - old);
}

/// The lower row of a limit: `c` is the value minus its lower bound. Only
/// pushes the value up.
pub(super) fn lower_row<D: Dof>(
    dof: &D,
    c: Fine,
    mass: Fine,
    ctx: &StepContext,
    use_bias: bool,
    accumulated: &mut Fine,
    vel: &mut Velocities,
) {
    let impulse = Row::limit(ctx, use_bias, c).impulse(mass, dof.rate(vel), c, *accumulated);
    let total = (*accumulated + impulse).max(FZERO);
    dof.apply(vel, total - *accumulated);
    *accumulated = total;
}

/// The upper row of a limit: `c` is the upper bound minus the value. Signs
/// are flipped so that `c` and the impulse are positive while it holds;
/// only pushes the value down.
pub(super) fn upper_row<D: Dof>(
    dof: &D,
    c: Fine,
    mass: Fine,
    ctx: &StepContext,
    use_bias: bool,
    accumulated: &mut Fine,
    vel: &mut Velocities,
) {
    let impulse = Row::limit(ctx, use_bias, c).impulse(mass, -dof.rate(vel), c, *accumulated);
    let total = (*accumulated + impulse).max(FZERO);
    dof.apply(vel, *accumulated - total);
    *accumulated = total;
}

/// A symmetric 2×2 effective-mass matrix `[[k11, k12], [k12, k22]]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Sym22 {
    pub k11: Fine,
    pub k12: Fine,
    pub k22: Fine,
}

impl Sym22 {
    /// The matrix of a point constraint between anchors `ra` on A and `rb`
    /// on B.
    pub(super) fn point(p: &Prepared, ra: V2, rb: V2) -> Self {
        let m = p.ma + p.mb;
        Self {
            k11: m + p.ia * ra.y * ra.y + p.ib * rb.y * rb.y,
            k12: -(p.ia * ra.x * ra.y) - p.ib * rb.x * rb.y,
            k22: m + p.ia * ra.x * ra.x + p.ib * rb.x * rb.x,
        }
    }

    /// `x` with `K x = b`.
    ///
    /// The determinant is formed exactly at 64 fractional bits, so a pair
    /// of heavy bodies (entries near 10⁻⁴) keeps its precision. A matrix
    /// that is singular, or so ill-conditioned that the determinant is lost
    /// in rounding, gets the least-squares answer instead: an effective-mass
    /// matrix is positive semi-definite, so at rank one its pseudo-inverse
    /// is `K / trace²`; at rank zero the answer is zero.
    pub(crate) fn solve(self, b: V2) -> V2 {
        let a11 = i128::from(self.k11.to_bits());
        let a12 = i128::from(self.k12.to_bits());
        let a22 = i128::from(self.k22.to_bits());
        let bx = i128::from(b.x.to_bits());
        let by = i128::from(b.y.to_bits());
        let trace = a11 + a22;
        if trace <= 0 {
            return V2::ZERO;
        }
        let trace_sq = trace.saturating_mul(trace);
        let det = (a11 * a22).saturating_sub(a12 * a12);
        if det <= trace_sq >> 40 {
            return V2::new(
                quotient((a11 * bx).saturating_add(a12 * by), trace_sq),
                quotient((a12 * bx).saturating_add(a22 * by), trace_sq),
            );
        }
        V2::new(
            quotient((a22 * bx).saturating_sub(a12 * by), det),
            quotient((a11 * by).saturating_sub(a12 * bx), det),
        )
    }
}

/// `num / den` as a `Fine`, where both share one scale and `den` is
/// positive; rounded to nearest, saturating.
fn quotient(num: i128, den: i128) -> Fine {
    // Keep `num << 32` inside an i128. A numerator that large only gives a
    // representable quotient over an equally large denominator, so dropping
    // the same low bits from both costs nothing that survives.
    let bits = 128 - num.unsigned_abs().leading_zeros();
    let (num, den) = if bits > 94 {
        let shift = bits - 94;
        (num >> shift, den >> shift)
    } else {
        (num, den)
    };
    if den <= 0 {
        return match num.signum() {
            1 => Fine::MAX,
            -1 => Fine::MIN,
            _ => FZERO,
        };
    }
    let scaled = num << 32;
    let half = den >> 1;
    let q = if scaled >= 0 {
        scaled.saturating_add(half) / den
    } else {
        -((half - scaled) / den)
    };
    Fine::from_bits(sat64(q))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(n: i64, d: i64) -> Fine {
        Fine::from_ratio(n, d)
    }

    #[test]
    fn sym22_solves_and_falls_back() {
        // [[2, 1], [1, 3]] x = [5, 10] → x = [1, 3].
        let k = Sym22 {
            k11: f(2, 1),
            k12: f(1, 1),
            k22: f(3, 1),
        };
        assert_eq!(
            k.solve(V2::new(f(5, 1), f(10, 1))),
            V2::new(f(1, 1), f(3, 1))
        );

        // Heavy bodies: entries of 1e-4 keep full precision.
        let small = f(1, 10_000);
        let k = Sym22 {
            k11: small,
            k12: FZERO,
            k22: small,
        };
        let x = k.solve(V2::new(f(1, 1), FZERO));
        assert!((x.x - f(10_000, 1)).abs() < f(1, 100), "{x:?}");

        // Rank one: [[1, 1], [1, 1]] — the least-squares answer.
        let k = Sym22 {
            k11: FONE,
            k12: FONE,
            k22: FONE,
        };
        let x = k.solve(V2::new(f(2, 1), f(2, 1)));
        assert_eq!(x, V2::new(FONE, FONE));

        // Rank zero.
        let zero = Sym22 {
            k11: FZERO,
            k12: FZERO,
            k22: FZERO,
        };
        assert_eq!(zero.solve(V2::new(FONE, FONE)), V2::ZERO);
    }

    #[test]
    fn unwind_wraps_into_half_turn() {
        let pi = Fine::from_bits(tau().to_bits() / 2);
        assert_eq!(unwind(f(1, 2)), f(1, 2));
        let wrapped = unwind(pi + f(1, 2));
        assert!(
            (wrapped - (f(1, 2) - pi)).abs() <= Fine::from_bits(2),
            "{wrapped:?}"
        );
        let wrapped = unwind(-(pi * f(5, 1)) + f(1, 4));
        assert!(
            (wrapped - (f(1, 4) - pi)).abs() <= Fine::from_bits(4),
            "{wrapped:?}"
        );
    }

    #[test]
    fn very_large_determinants_preserve_the_quotient_or_saturate() {
        assert_eq!(quotient(1 << 110, 1 << 111), Fine::from_ratio(1, 2));
        assert_eq!(quotient(1 << 110, 1), Fine::MAX);
        assert_eq!(quotient(-(1 << 110), 1), Fine::MIN);
        assert_eq!(quotient(0, 0), FZERO);
    }
}
