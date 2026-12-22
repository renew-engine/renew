//! One-dimensional constraint rows: the unit every contact and joint is solved in.
//!
//! A row constrains the relative velocity of two bodies along one Jacobian
//! `J = [-lin, ang_a, lin, ang_b]`:
//!
//! ```text
//! jv = lin · (v_b - v_a) + ang_a · w_a + ang_b · w_b
//! ```
//!
//! A contact's Jacobian is frozen for the step. Its position error is re-evaluated
//! every substep from the motion the bodies have accumulated since the step
//! began (`C = c0 + J · Δ`), which is what lets a few substeps hold deep stacks
//! without rebuilding anything. A joint's rows are re-measured within the step
//! once its bodies have turned (see the solver).

use crate::math::{Hi, HiMat3, HiVec3, bits, sat};
use renew_fixed::{Fixed, Vec3};

/// The solver's view of one body for the step in progress.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SolverBody {
    /// Linear velocity of the centre of mass.
    pub v: Vec3,
    /// Angular velocity.
    pub w: Vec3,
    /// Translation accumulated since the step began.
    pub dp: Vec3,
    /// Rotation accumulated since the step began, as a rotation vector (radians).
    pub dth: Vec3,
    /// Inverse mass per world axis (zero on a locked axis, all zero if not dynamic).
    pub inv_mass: HiVec3,
    /// World-space inverse inertia.
    pub inv_inertia: HiMat3,
}

impl SolverBody {
    /// The immovable body every static collider and sleeping body is solved against.
    pub(crate) const FIXED: Self = Self {
        v: Vec3::ZERO,
        w: Vec3::ZERO,
        dp: Vec3::ZERO,
        dth: Vec3::ZERO,
        inv_mass: HiVec3::ZERO,
        inv_inertia: HiMat3::ZERO,
    };
}

/// Soft-constraint coefficients for one substep length.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Softness {
    /// Position error to bias velocity, 1/s.
    pub bias_rate: Fixed,
    /// Fraction of the rigid effective mass used while the bias is active.
    pub mass_scale: Fixed,
    /// How strongly the accumulated impulse is relaxed.
    pub impulse_scale: Fixed,
    /// `impulse_scale / mass_scale` with 32 fractional bits: a lock row's compliance per
    /// unit of its inverse effective mass (zero for a rigid row).
    pub compliance: Hi,
}

impl Softness {
    /// Coefficients for a constraint that behaves like a spring of the given
    /// frequency and damping ratio, independent of the masses involved.
    /// Zero hertz gives a rigid row with no position correction.
    pub(crate) fn new(hertz: Fixed, damping_ratio: Fixed, h: Fixed) -> Self {
        if hertz <= Fixed::ZERO {
            return Self {
                bias_rate: Fixed::ZERO,
                mass_scale: Fixed::ONE,
                impulse_scale: Fixed::ZERO,
                compliance: Hi::ZERO,
            };
        }
        let omega = Fixed::PI * hertz * Fixed::from_int(2);
        let a1 = damping_ratio * Fixed::from_int(2) + h * omega;
        let a2 = h * omega * a1;
        let a3 = Fixed::ONE / (Fixed::ONE + a2);
        let (mass_scale, impulse_scale) = (a2 * a3, a3);
        let compliance = if mass_scale > Fixed::ZERO && impulse_scale > Fixed::ZERO {
            Hi(sat((bits(impulse_scale) << 32) / bits(mass_scale)))
        } else {
            Hi::ZERO
        };
        Self {
            bias_rate: crate::math::div(omega, a1),
            mass_scale,
            impulse_scale,
            compliance,
        }
    }
}

/// What a row holds its bodies to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RowKind {
    /// `C >= 0` with a non-negative impulse; while `C > 0` it only stops the gap closing this substep.
    Limit,
    /// An implicit spring-damper pulling `C` to zero, with a force cap. Joint equality rows
    /// are of this kind too, with the stiffness of the joint softness (see [`Row::equality`]).
    Spring,
    /// A velocity target with a force cap and no position error.
    Motor,
}

/// Per-substep constants every row constructor needs.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RowCtx {
    /// Substep length, seconds.
    pub h: Fixed,
    /// Whole step length, seconds (the substep length times the substep count).
    pub dt: Fixed,
    /// `1 / h`.
    pub inv_h: Fixed,
    /// Softness of rigid joint rows.
    pub joint_soft: Softness,
    /// Softness of joint limit rows: the joint softness, capped like contacts at a quarter
    /// of the substep rate (limits are swept one row at a time, where stiffer rows gain energy).
    pub limit_soft: Softness,
    /// Softness of contact rows between two moving bodies.
    pub contact_soft: Softness,
    /// Softness of contact rows against something immovable (stiffer: nothing can give way behind it).
    pub static_soft: Softness,
    /// Cap on contact push-out speed, m/s.
    pub max_push: Fixed,
}

/// One constraint row. See the module docs for the Jacobian convention.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Row {
    /// Solver index of body A.
    pub a: u32,
    /// Solver index of body B.
    pub b: u32,
    /// Linear direction: `+lin` on B, `-lin` on A.
    pub lin: Vec3,
    /// Angular Jacobian on A.
    pub ang_a: Vec3,
    /// Angular Jacobian on B.
    pub ang_b: Vec3,
    ma: HiVec3,
    mb: HiVec3,
    ia: HiVec3,
    ib: HiVec3,
    /// Rigid effective mass `1 / K`.
    pub eff: Fixed,
    /// Effective mass while the row is soft.
    pub eff_soft: Fixed,
    /// Relaxation of the accumulated impulse while the row is soft.
    pub impulse_scale: Fixed,
    /// Position error to bias velocity, 1/s.
    pub rate: Fixed,
    /// Cap on the magnitude of the corrective bias velocity.
    pub max_bias: Fixed,
    /// Position error at the start of the step (metres or radians).
    pub c0: Fixed,
    /// Constant added to the velocity error (minus the target velocity of a motor).
    pub vel: Fixed,
    /// Lower bound on the accumulated impulse.
    pub lo: Fixed,
    /// Upper bound on the accumulated impulse.
    pub hi: Fixed,
    /// Accumulated impulse of the current substep (warm-started from the last), **in the
    /// row's own unit of `2^-shift` N·s**: read and write real values through
    /// [`Row::true_impulse`] and friends. `eff`, `eff_soft`, `lo` and `hi` use the same unit.
    pub impulse: Fixed,
    /// Binary scale of the row's impulse unit. A row on a small part has an effective mass
    /// far below one step of the number format (the inertia of a 50 g part is a few
    /// millionths of a kg·m²); counting its impulses in units of `2^-shift` keeps the
    /// effective mass and the impulse representable instead of rounding both to zero.
    pub shift: u8,
    /// What the row enforces.
    pub kind: RowKind,
    /// Which of the owning joint's warm-start slots this row uses.
    pub slot: u8,
    /// How the position error follows the joint's anchors: see [`AnchorError`].
    pub anchor: AnchorError,
    /// The position error the row was built with, before any per-substep refresh.
    pub c_start: Fixed,
    /// Compliance of a spring row, `1 / (h (c + h k))`; zero for every other kind.
    pub gamma: Hi,
    /// Set on a spring row whose group's last solve did not converge: its impulse is then
    /// not carried into the next substep or step.
    pub stale: bool,
    /// A joint row that holds a position (built by [`Row::equality`]) rather than a spring
    /// the user asked for: equally soft in both passes, without position correction in the
    /// relax pass.
    pub lock: bool,
}

/// How a joint row's position error is refreshed from the true anchor positions each substep.
///
/// The solver normally tracks a row's error to first order in the motion since the step
/// began. For rows that hold two anchor points together that is not enough once a body
/// turns through a large angle within one step, so those rows have their error recomputed
/// from the bodies' current orientations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AnchorError {
    /// First-order tracking only.
    Linear,
    /// The error is the component of the anchor gap along the (world-fixed) row direction.
    Point,
    /// The error is the distance between the anchors.
    Radial,
}

/// The binary scale for the impulse unit of a row with inverse effective mass `k`: chosen
/// so that the effective mass in that unit is at least an eighth, at most sixteen bits.
fn unit_shift(k: Hi) -> u32 {
    if k.0 <= 0 {
        return 0;
    }
    let bit_len = 64 - k.0.leading_zeros();
    bit_len.saturating_sub(36).min(16)
}

/// `2^shift / k` as a `Fixed`; zero when `k` is not positive.
fn scaled_recip(k: Hi, shift: u32) -> Fixed {
    if k.0 <= 0 {
        return Fixed::ZERO;
    }
    let d = i128::from(k.0);
    Fixed::from_bits(sat(((1i128 << (48 + shift)) + d / 2) / d))
}

/// A bound large enough to mean "unlimited" without risking saturation in sums.
pub(crate) const UNBOUNDED: Fixed = Fixed::from_int(1 << 28);

/// The stiffest a joint lock row may be, as a power of two: its compliance is at least
/// `K / 2^LOCK_STIFFEST` for a row of inverse effective mass `K`. At the default joint
/// frequency the soft constraint is about 1/800 of `K` and this floor does not bind; it
/// binds only for joint frequencies far above the substep rate and for `joint_hertz` zero.
pub(crate) const LOCK_STIFFEST: u32 = 12;

impl Row {
    /// A row that constrains nothing; used to fill fixed-size arrays.
    pub(crate) const EMPTY: Self = Self {
        a: 0,
        b: 0,
        lin: Vec3::ZERO,
        ang_a: Vec3::ZERO,
        ang_b: Vec3::ZERO,
        ma: HiVec3::ZERO,
        mb: HiVec3::ZERO,
        ia: HiVec3::ZERO,
        ib: HiVec3::ZERO,
        eff: Fixed::ZERO,
        eff_soft: Fixed::ZERO,
        impulse_scale: Fixed::ZERO,
        rate: Fixed::ZERO,
        max_bias: Fixed::ZERO,
        c0: Fixed::ZERO,
        vel: Fixed::ZERO,
        lo: Fixed::ZERO,
        hi: Fixed::ZERO,
        impulse: Fixed::ZERO,
        kind: RowKind::Motor,
        slot: 0,
        anchor: AnchorError::Linear,
        c_start: Fixed::ZERO,
        gamma: Hi::ZERO,
        stale: false,
        lock: false,
        shift: 0,
    };

    /// The Jacobian and effective mass, with no bias and no bounds.
    fn base(
        a: (u32, &SolverBody),
        b: (u32, &SolverBody),
        lin: Vec3,
        ang_a: Vec3,
        ang_b: Vec3,
    ) -> (Self, Hi) {
        let ma = a.1.inv_mass.mul_components(lin);
        let mb = b.1.inv_mass.mul_components(lin);
        let ia = a.1.inv_inertia.mul_vec(ang_a);
        let ib = b.1.inv_inertia.mul_vec(ang_b);
        let k = ma
            .dot(lin)
            .add(mb.dot(lin))
            .add(ia.dot(ang_a))
            .add(ib.dot(ang_b));
        let shift = unit_shift(k);
        let eff = scaled_recip(k, shift);
        (
            Self {
                a: a.0,
                b: b.0,
                lin,
                ang_a,
                ang_b,
                ma: ma.shifted_down(shift),
                mb: mb.shifted_down(shift),
                ia: ia.shifted_down(shift),
                ib: ib.shifted_down(shift),
                eff,
                eff_soft: eff,
                impulse_scale: Fixed::ZERO,
                rate: Fixed::ZERO,
                max_bias: UNBOUNDED,
                c0: Fixed::ZERO,
                vel: Fixed::ZERO,
                lo: -UNBOUNDED,
                hi: UNBOUNDED,
                impulse: Fixed::ZERO,
                kind: RowKind::Motor,
                slot: 0,
                anchor: AnchorError::Linear,
                c_start: Fixed::ZERO,
                gamma: Hi::ZERO,
                stale: false,
                lock: false,
                shift: shift as u8,
            },
            k,
        )
    }

    fn softened(mut self, soft: &Softness) -> Self {
        self.eff_soft = self.eff * soft.mass_scale;
        self.impulse_scale = soft.impulse_scale;
        self.rate = soft.bias_rate;
        self
    }

    /// A joint row holding the position error `c0` at zero.
    ///
    /// It is solved as what the soft constraint is: an implicit spring-damper whose
    /// stiffness and damping scale with the row's own effective mass, `k = m ω²` and
    /// `c = 2 ζ m ω`, for the joint frequency `ω` and damping ratio `ζ`. Written in
    /// compliance form that is the bias rate `ω / (2ζ + hω)` and the compliance
    /// `γ = K / a`, `a = hω (2ζ + hω)` (`K` the row's inverse effective mass), which gives
    /// exactly the soft-step update `Δλ = -m_s (jv + rate C) - s λ` row by row. As a spring
    /// row it is solved together with every other joint row of its group (see the solver),
    /// so a chain of joints is one implicit step instead of a sweep that lags along it.
    /// Zero hertz gives a rigid row with no position correction.
    pub(crate) fn equality(
        ctx: &RowCtx,
        a: (u32, &SolverBody),
        b: (u32, &SolverBody),
        lin: Vec3,
        ang_a: Vec3,
        ang_b: Vec3,
        c0: Fixed,
    ) -> Self {
        let (row, k) = Self::base(a, b, lin, ang_a, ang_b);
        let mut row = row.softened(&ctx.joint_soft);
        row.kind = RowKind::Spring;
        row.lock = true;
        row.c0 = c0;
        row.set_lock_compliance(k, &ctx.joint_soft);
        row
    }

    /// The compliance `γ = K / a` of a lock row with inverse effective mass `k`, and the
    /// soft effective mass and impulse relaxation that go with it (see [`Row::equality`]).
    ///
    /// The compliance is never less than `K / 2^LOCK_STIFFEST` (see [`LOCK_STIFFEST`]),
    /// whatever the joint frequency, so the system of a group's rows is positive definite
    /// with a smallest eigenvalue no less than that fraction of its diagonal, even when its
    /// rows are redundant (a closed loop, two joints on one pair of bodies). Redundant rows
    /// then share the load like parallel springs instead of fighting over it.
    fn set_lock_compliance(&mut self, k: Hi, soft: &Softness) {
        // 1 / a = impulse_scale / mass_scale; zero when the row is rigid.
        let soft_compliance = sat((i128::from(k.0) * i128::from(soft.compliance.0)) >> 32);
        let floor = if k.0 > 0 {
            (k.0 >> LOCK_STIFFEST).max(1)
        } else {
            0
        };
        if soft_compliance >= floor && soft_compliance > 0 {
            // The joint softness as it is (the floor does not bind): the soft step's own
            // coefficients, `m_s / K` and `1 / (1 + a)`, with no division per row.
            self.gamma = Hi(soft_compliance);
            self.eff_soft = self.eff * soft.mass_scale;
            self.impulse_scale = soft.impulse_scale;
            return;
        }
        let compliance = soft_compliance.max(floor);
        self.gamma = Hi(compliance);
        let total = k.add(self.gamma);
        self.eff_soft = scaled_recip(total, u32::from(self.shift));
        self.impulse_scale = if total.0 > 0 && compliance > 0 {
            Fixed::from_bits(sat((i128::from(compliance) << 16) / i128::from(total.0)))
        } else {
            Fixed::ZERO
        };
    }

    /// A joint limit: keeps `C >= 0`, where `c0` is the current distance to the limit.
    pub(crate) fn limit(
        ctx: &RowCtx,
        a: (u32, &SolverBody),
        b: (u32, &SolverBody),
        lin: Vec3,
        ang_a: Vec3,
        ang_b: Vec3,
        c0: Fixed,
    ) -> Self {
        let (mut row, _) = Self::base(a, b, lin, ang_a, ang_b);
        row.kind = RowKind::Limit;
        row.c0 = c0;
        row.lo = Fixed::ZERO;
        row.softened(&ctx.limit_soft)
    }

    /// A contact row: a limit with the contact softness and push-out cap.
    pub(crate) fn contact(
        ctx: &RowCtx,
        a: (u32, &SolverBody),
        b: (u32, &SolverBody),
        lin: Vec3,
        ang_a: Vec3,
        ang_b: Vec3,
        c0: Fixed,
        against_static: bool,
    ) -> Self {
        let (mut row, _) = Self::base(a, b, lin, ang_a, ang_b);
        row.kind = RowKind::Limit;
        row.c0 = c0;
        row.lo = Fixed::ZERO;
        row.max_bias = ctx.max_push;
        row.softened(if against_static {
            &ctx.static_soft
        } else {
            &ctx.contact_soft
        })
    }

    /// An implicit spring-damper pulling the error `c0` to zero.
    ///
    /// `stiffness` is N/m (or N·m/rad), `damping` N·s/m (or N·m·s/rad), `max_force` the
    /// force (or torque) cap with zero meaning unlimited. The spring is integrated
    /// implicitly; the solver solves all spring rows that share bodies as one system and
    /// scales their carried-over impulses by an exact line search, which keeps the step
    /// from gaining energy at any stiffness, damping or mass ratio (see the solver).
    /// `None` when both coefficients are zero.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spring(
        ctx: &RowCtx,
        a: (u32, &SolverBody),
        b: (u32, &SolverBody),
        lin: Vec3,
        ang_a: Vec3,
        ang_b: Vec3,
        c0: Fixed,
        stiffness: Fixed,
        damping: Fixed,
        max_force: Fixed,
    ) -> Option<Self> {
        // A negative stiffness or damping would be a spring that pushes away from its rest
        // point or a damper that speeds motion up: both feed energy in. They are taken as
        // zero (the public spring and drive types document this).
        let (stiffness, damping) = (stiffness.max(Fixed::ZERO), damping.max(Fixed::ZERO));
        let denom = damping + ctx.h * stiffness;
        if denom <= Fixed::ZERO {
            return None;
        }
        let (mut row, k) = Self::base(a, b, lin, ang_a, ang_b);
        // gamma = 1 / (h * (c + h k)), kept with 32 fractional bits.
        let gamma = Hi(sat((bits(ctx.inv_h) << 32) / bits(denom)));
        row.kind = RowKind::Spring;
        row.c0 = c0;
        row.gamma = gamma;
        let total = k.add(gamma);
        row.eff_soft = scaled_recip(total, u32::from(row.shift));
        // gamma / (K + gamma), a pure number.
        row.impulse_scale = if total.0 > 0 {
            Fixed::from_bits(sat((i128::from(gamma.0) << 16) / i128::from(total.0)))
        } else {
            Fixed::ZERO
        };
        row.rate = stiffness / denom;
        if max_force > Fixed::ZERO {
            let cap = max_force * ctx.h;
            row.set_bounds(-cap, cap);
        }
        Some(row)
    }

    /// A motor driving the row velocity `jv` to `target_velocity` with at most `max_force`.
    pub(crate) fn motor(
        ctx: &RowCtx,
        a: (u32, &SolverBody),
        b: (u32, &SolverBody),
        lin: Vec3,
        ang_a: Vec3,
        ang_b: Vec3,
        target_velocity: Fixed,
        max_force: Fixed,
    ) -> Self {
        let (mut row, _) = Self::base(a, b, lin, ang_a, ang_b);
        row.kind = RowKind::Motor;
        row.vel = -target_velocity;
        let cap = max_force.max(Fixed::ZERO) * ctx.h;
        row.set_bounds(-cap, cap);
        row
    }

    /// A friction-like row: zero target velocity, bounds set by the caller each pass.
    pub(crate) fn friction(
        a: (u32, &SolverBody),
        b: (u32, &SolverBody),
        lin: Vec3,
        ang_a: Vec3,
        ang_b: Vec3,
    ) -> Self {
        let (mut row, _) = Self::base(a, b, lin, ang_a, ang_b);
        row.lo = Fixed::ZERO;
        row.hi = Fixed::ZERO;
        row
    }

    /// Replaces the Jacobian of a joint row (its bodies have moved and its lever arms turned)
    /// and rebuilds everything derived from it, keeping the accumulated impulse and the
    /// bounds in N·s. Joint rows only: a limit keeps the joint limit softness, a spring its
    /// compliance, a lock its lock compliance.
    pub(crate) fn set_jacobian(
        &mut self,
        ctx: &RowCtx,
        bodies: &[SolverBody],
        lin: Vec3,
        ang_a: Vec3,
        ang_b: Vec3,
    ) {
        let carried = self.true_impulse_fine();
        let old_shift = u32::from(self.shift);
        let (a, b) = (&bodies[self.a as usize], &bodies[self.b as usize]);
        let ma = a.inv_mass.mul_components(lin);
        let mb = b.inv_mass.mul_components(lin);
        let ia = a.inv_inertia.mul_vec(ang_a);
        let ib = b.inv_inertia.mul_vec(ang_b);
        let k = ma
            .dot(lin)
            .add(mb.dot(lin))
            .add(ia.dot(ang_a))
            .add(ib.dot(ang_b));
        let shift = unit_shift(k);
        self.lin = lin;
        self.ang_a = ang_a;
        self.ang_b = ang_b;
        self.ma = ma.shifted_down(shift);
        self.mb = mb.shifted_down(shift);
        self.ia = ia.shifted_down(shift);
        self.ib = ib.shifted_down(shift);
        self.shift = shift as u8;
        self.eff = scaled_recip(k, shift);
        if self.lock {
            self.set_lock_compliance(k, &ctx.joint_soft);
        } else {
            match self.kind {
                RowKind::Spring => {
                    let total = k.add(self.gamma);
                    self.eff_soft = scaled_recip(total, shift);
                    self.impulse_scale = if total.0 > 0 {
                        Fixed::from_bits(
                            sat((i128::from(self.gamma.0) << 16) / i128::from(total.0)),
                        )
                    } else {
                        Fixed::ZERO
                    };
                }
                RowKind::Limit => self.eff_soft = self.eff * ctx.limit_soft.mass_scale,
                RowKind::Motor => self.eff_soft = self.eff,
            }
        }
        // Bounds are kept in N·s; "unbounded" stays unbounded in any unit.
        let rescale = |v: Fixed| {
            if v.abs() >= UNBOUNDED || shift == old_shift {
                v
            } else if old_shift == 0 {
                Fixed::from_bits(sat(bits(v) << shift))
            } else {
                Fixed::from_bits(crate::math::shr_round(bits(v) << shift, old_shift))
            }
        };
        self.lo = rescale(self.lo);
        self.hi = rescale(self.hi);
        self.set_true_impulse_fine(carried);
    }

    /// The accumulated impulse in N·s (or N·m·s), rounded to the number format.
    #[inline]
    pub(crate) fn true_impulse(&self) -> Fixed {
        if self.shift == 0 {
            self.impulse
        } else {
            Fixed::from_bits(crate::math::shr_round(
                bits(self.impulse),
                u32::from(self.shift),
            ))
        }
    }

    /// The accumulated impulse in N·s with 32 fractional bits (exact: `shift` is at most 16).
    #[inline]
    pub(crate) fn true_impulse_fine(&self) -> Hi {
        Hi(sat(
            bits(self.impulse) << (16 - u32::from(self.shift.min(16)))
        ))
    }

    /// Sets the accumulated impulse from a value in N·s, without applying anything.
    #[inline]
    pub(crate) fn set_true_impulse(&mut self, impulse: Fixed) {
        self.impulse = self.in_row_unit(impulse);
    }

    /// Sets the accumulated impulse from a value in N·s with 32 fractional bits.
    #[inline]
    pub(crate) fn set_true_impulse_fine(&mut self, impulse: Hi) {
        let down = 16 - u32::from(self.shift.min(16));
        self.impulse = if down == 0 {
            Fixed::from_bits(impulse.0)
        } else {
            Fixed::from_bits(crate::math::shr_round(i128::from(impulse.0), down))
        };
    }

    /// Sets the impulse bounds from values in N·s.
    #[inline]
    pub(crate) fn set_bounds(&mut self, lo: Fixed, hi: Fixed) {
        self.lo = self.in_row_unit(lo);
        self.hi = self.in_row_unit(hi);
    }

    /// Moves the accumulated impulse to `target` (N·s), applying the difference to the bodies.
    #[inline]
    pub(crate) fn drive_to(&mut self, bodies: &mut [SolverBody], target: Fixed) {
        let next = self.in_row_unit(target);
        let change = next - self.impulse;
        self.impulse = next;
        if change != Fixed::ZERO {
            self.apply(bodies, change);
        }
    }

    /// The velocity a spring row's compliance gives up for an impulse `impulse` in row units.
    #[inline]
    pub(crate) fn compliance(&self, impulse: Fixed) -> Fixed {
        Fixed::from_bits(crate::math::shr_round(
            i128::from(self.gamma.0) * bits(impulse),
            32 + u32::from(self.shift),
        ))
    }

    #[inline]
    fn in_row_unit(&self, value: Fixed) -> Fixed {
        Fixed::from_bits(sat(bits(value) << u32::from(self.shift)))
    }

    /// The row velocity `jv` for the bodies' current velocities.
    #[inline]
    pub(crate) fn velocity(&self, bodies: &[SolverBody]) -> Fixed {
        let (a, b) = (&bodies[self.a as usize], &bodies[self.b as usize]);
        self.project(a.v, b.v, a.w, b.w)
    }

    /// `lin · (lb - la) + ang_a · wa + ang_b · wb`, summed at full width and rounded once.
    #[inline]
    fn project(&self, la: Vec3, lb: Vec3, wa: Vec3, wb: Vec3) -> Fixed {
        let d = |p: Fixed, q: Fixed| i128::from(p.to_bits().wrapping_sub(q.to_bits()));
        let sum = bits(self.lin.x) * d(lb.x, la.x)
            + bits(self.lin.y) * d(lb.y, la.y)
            + bits(self.lin.z) * d(lb.z, la.z)
            + bits(self.ang_a.x) * bits(wa.x)
            + bits(self.ang_a.y) * bits(wa.y)
            + bits(self.ang_a.z) * bits(wa.z)
            + bits(self.ang_b.x) * bits(wb.x)
            + bits(self.ang_b.y) * bits(wb.y)
            + bits(self.ang_b.z) * bits(wb.z);
        Fixed::from_bits(crate::math::shr_round(sum, 16))
    }

    /// What the bodies' motion since the start of the step adds to the position error, to first order.
    #[inline]
    pub(crate) fn drift(&self, bodies: &[SolverBody]) -> Fixed {
        let (a, b) = (&bodies[self.a as usize], &bodies[self.b as usize]);
        self.project(a.dp, b.dp, a.dth, b.dth)
    }

    /// The position error now: the error at the start of the step plus what the bodies have moved since.
    #[inline]
    pub(crate) fn error(&self, bodies: &[SolverBody]) -> Fixed {
        let (a, b) = (&bodies[self.a as usize], &bodies[self.b as usize]);
        self.c0 + self.project(a.dp, b.dp, a.dth, b.dth)
    }

    /// Applies an impulse along the row.
    #[inline]
    pub(crate) fn apply(&self, bodies: &mut [SolverBody], impulse: Fixed) {
        let a = &mut bodies[self.a as usize];
        a.v -= self.ma.scale(impulse);
        a.w += self.ia.scale(impulse);
        let b = &mut bodies[self.b as usize];
        b.v += self.mb.scale(impulse);
        b.w += self.ib.scale(impulse);
    }

    /// Re-applies the accumulated impulse at the start of a substep.
    #[inline]
    pub(crate) fn warm_start(&self, bodies: &mut [SolverBody]) {
        if self.impulse != Fixed::ZERO {
            self.apply(bodies, self.impulse);
        }
    }

    /// One Gauss-Seidel update of this row. `use_bias` is true in the solve pass and
    /// false in the relax pass, where rigid rows only remove velocity error.
    #[inline]
    pub(crate) fn solve(&mut self, bodies: &mut [SolverBody], use_bias: bool, inv_h: Fixed) {
        let (eff, bias, scale) = match self.kind {
            RowKind::Motor => (self.eff, Fixed::ZERO, Fixed::ZERO),
            RowKind::Spring => (
                self.eff_soft,
                self.error(bodies) * self.rate,
                self.impulse_scale,
            ),
            RowKind::Limit => {
                let c = self.error(bodies);
                if c > Fixed::ZERO {
                    (self.eff, c * inv_h, Fixed::ZERO)
                } else if use_bias {
                    (
                        self.eff_soft,
                        (c * self.rate).max(-self.max_bias),
                        self.impulse_scale,
                    )
                } else {
                    (self.eff, Fixed::ZERO, Fixed::ZERO)
                }
            }
        };
        let jv = self.velocity(bodies);
        let delta = -(eff * (jv + bias + self.vel)) - scale * self.impulse;
        let next = (self.impulse + delta).max(self.lo).min(self.hi);
        let applied = next - self.impulse;
        self.impulse = next;
        if applied != Fixed::ZERO {
            self.apply(bodies, applied);
        }
    }
}

#[test]
fn a_rigid_spring_on_locked_axes_keeps_zero_effective_mass_after_turning()
-> Result<(), &'static str> {
    let h = Fixed::from_ratio(1, 60);
    let soft = Softness::new(Fixed::ONE, Fixed::ONE, h);
    let ctx = RowCtx {
        dt: h,
        h,
        inv_h: Fixed::ONE / h,
        joint_soft: soft,
        limit_soft: soft,
        contact_soft: soft,
        static_soft: soft,
        max_push: Fixed::ONE,
    };
    let bodies = [SolverBody::FIXED; 2];
    let mut row = Row::spring(
        &ctx,
        (0, &bodies[0]),
        (1, &bodies[1]),
        Vec3::X,
        Vec3::ZERO,
        Vec3::ZERO,
        Fixed::ONE,
        Fixed::ONE,
        Fixed::MAX,
        Fixed::ZERO,
    )
    .ok_or("damped spring")?;
    assert_eq!(row.eff_soft, Fixed::ZERO);
    row.set_jacobian(&ctx, &bodies, Vec3::Y, Vec3::ZERO, Vec3::ZERO);
    assert_eq!(row.impulse_scale, Fixed::ZERO);
    assert_eq!(row.eff_soft, Fixed::ZERO);
    Ok(())
}
