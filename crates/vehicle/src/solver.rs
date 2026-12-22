//! A small sequential-impulse solver for one vehicle's wheel and drivetrain rows.
//!
//! It holds the velocities of a few rigid bodies (the chassis and any moving body a wheel
//! stands on) and of a few scalar spins (wheels, engine), all at 32 fractional bits, and
//! rows that each drive one relative velocity toward a target with an impulse held within
//! bounds. Bounds may follow another row's impulse (friction from the normal load, a limited
//! slip differential from the clutch torque). The results become forces the rigid-body world
//! applies over the step, so the vehicle needs nothing from that world but its public API.

use renew_fixed::{Fine, FineMat3, FineVec3, Fixed, Vec3};

/// Marks a row end that is not a body.
pub(crate) const NO_BODY: u8 = u8::MAX;

/// A vector at 32 fractional bits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Fv {
    x: Fine,
    y: Fine,
    z: Fine,
}

impl Fv {
    pub(crate) fn from_vec3(v: Vec3) -> Self {
        Self {
            x: Fine::from_fixed(v.x),
            y: Fine::from_fixed(v.y),
            z: Fine::from_fixed(v.z),
        }
    }

    pub(crate) fn to_vec3(self) -> Vec3 {
        Vec3::new(self.x.to_fixed(), self.y.to_fixed(), self.z.to_fixed())
    }

    fn dot(self, v: Vec3) -> Fine {
        self.x.scale(v.x) + self.y.scale(v.y) + self.z.scale(v.z)
    }

    /// `self += inv_mass ∘ dir · delta` (per-axis inverse mass).
    fn add_mass_scaled(&mut self, inv_mass: FineVec3, dir: Vec3, delta: Fixed) {
        self.x += inv_mass.x.scale(delta).scale(dir.x);
        self.y += inv_mass.y.scale(delta).scale(dir.y);
        self.z += inv_mass.z.scale(delta).scale(dir.z);
    }

    /// `self += v · s`.
    fn add_scaled(&mut self, v: Fv, s: Fixed) {
        self.x += v.x.scale(s);
        self.y += v.y.scale(s);
        self.z += v.z.scale(s);
    }

    fn sub_scaled(&mut self, v: Fv, s: Fixed) {
        self.add_scaled(v, -s);
    }
}

/// `n · M⁻¹ n` for a per-axis inverse mass.
fn mass_term(inv_mass: FineVec3, n: Vec3) -> Fine {
    inv_mass.x.scale(n.x).scale(n.x)
        + inv_mass.y.scale(n.y).scale(n.y)
        + inv_mass.z.scale(n.z).scale(n.z)
}

/// `value` held within the two bounds, whichever order they come in.
fn clamp_ordered(value: Fixed, a: Fixed, b: Fixed) -> Fixed {
    value.max(a.min(b)).min(a.max(b))
}

/// A rigid body as the solver sees it.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SolverBody {
    pub(crate) v: Fv,
    pub(crate) w: Fv,
    /// Inverse mass along each world axis (zero on a locked axis).
    inv_mass: FineVec3,
    inv_inertia: FineMat3,
    pub(crate) com: Vec3,
}

/// How a row's impulse bounds are found each iteration.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Bound {
    /// The bounds given when the row was made.
    #[default]
    Fixed,
    /// `±mu · λ(normal)`.
    Friction { normal: u16, mu: Fixed },
    /// `±(base + per_normal · λ(normal))`; `normal` may be `u16::MAX` for none.
    Resistance {
        normal: u16,
        base: Fixed,
        per_normal: Fixed,
    },
    /// `±(base + per_source · |λ(source)|)`.
    Follow {
        source: u16,
        base: Fixed,
        per_source: Fixed,
    },
}

/// One scalar spin's share in a row.
#[derive(Clone, Copy, Debug, Default)]
struct Term {
    dof: u16,
    coef: Fixed,
    /// `coef · inverse inertia`.
    gain: Fine,
}

/// One row.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Row {
    a: u8,
    b: u8,
    n: Vec3,
    ra: Vec3,
    rb: Vec3,
    ia: Fv,
    ib: Fv,
    first_term: u32,
    term_count: u32,
    eff: Fine,
    soft: Fine,
    target: Fixed,
    lo: Fixed,
    hi: Fixed,
    bound: Bound,
    pub(crate) lambda: Fixed,
}

/// The solver: bodies, spins and rows, reused from tick to tick.
#[derive(Clone, Debug, Default)]
pub(crate) struct Solver {
    pub(crate) bodies: Vec<SolverBody>,
    pub(crate) spins: Vec<Fine>,
    spin_inv: Vec<Fine>,
    pub(crate) rows: Vec<Row>,
    terms: Vec<Term>,
}

impl Solver {
    pub(crate) fn clear(&mut self) {
        self.bodies.clear();
        self.spins.clear();
        self.spin_inv.clear();
        self.rows.clear();
        self.terms.clear();
    }

    /// Adds a body with its (predicted) velocities, real-unit inverse mass per world axis and
    /// world inverse inertia (both zero along locked axes); returns its slot.
    pub(crate) fn add_body(
        &mut self,
        v: Vec3,
        w: Vec3,
        inv_mass: FineVec3,
        inv_inertia: FineMat3,
        com: Vec3,
    ) -> u8 {
        let slot = u8::try_from(self.bodies.len()).unwrap_or(NO_BODY);
        if slot != NO_BODY {
            self.bodies.push(SolverBody {
                v: Fv::from_vec3(v),
                w: Fv::from_vec3(w),
                inv_mass,
                inv_inertia,
                com,
            });
        }
        slot
    }

    /// Adds a spin with its velocity (rad/s) and inverse inertia; returns its index.
    pub(crate) fn add_spin(&mut self, velocity: Fixed, inv_inertia: Fine) -> u16 {
        let index = u16::try_from(self.spins.len()).unwrap_or(u16::MAX);
        self.spins.push(Fine::from_fixed(velocity));
        self.spin_inv.push(inv_inertia);
        index
    }

    /// Starts a row along `n` at world `point` between bodies `a` and `b` (either may be
    /// [`NO_BODY`]): its velocity is `n · (v_a(point) − v_b(point))` plus the spin terms
    /// added next. Returns the row index.
    pub(crate) fn start_row(&mut self, a: u8, b: u8, point: Vec3, n: Vec3) -> u16 {
        let index = u16::try_from(self.rows.len()).unwrap_or(u16::MAX);
        let mut row = Row {
            a,
            b,
            n,
            first_term: u32::try_from(self.terms.len()).unwrap_or(u32::MAX),
            ..Row::default()
        };
        if let Some(body) = self.bodies.get(usize::from(a)) {
            row.ra = (point - body.com).cross(n);
        }
        if let Some(body) = self.bodies.get(usize::from(b)) {
            row.rb = (point - body.com).cross(n);
        }
        self.rows.push(row);
        index
    }

    /// Adds `coef · ω(dof)` to the velocity of the row started last.
    pub(crate) fn term(&mut self, dof: u16, coef: Fixed) {
        let Some(inv) = self.spin_inv.get(usize::from(dof)).copied() else {
            return;
        };
        if let Some(row) = self.rows.last_mut() {
            self.terms.push(Term {
                dof,
                coef,
                gain: inv.scale(coef),
            });
            row.term_count += 1;
        }
    }

    /// Finishes the row started last: it drives its velocity toward `target` (m/s or rad/s)
    /// with softness `soft` (velocity per unit impulse, zero for a hard row), its impulse held
    /// within `lo..=hi` or by `bound`, starting from `warm`.
    pub(crate) fn finish_row(
        &mut self,
        target: Fixed,
        soft: Fine,
        lo: Fixed,
        hi: Fixed,
        bound: Bound,
        warm: Fixed,
    ) {
        let Some(mut row) = self.rows.last().copied() else {
            return;
        };
        let mut k = Fine::ZERO;
        if let Some(body) = self.bodies.get(usize::from(row.a)) {
            let ia = body.inv_inertia.mul_vec_fine(row.ra);
            row.ia = Fv {
                x: ia.x,
                y: ia.y,
                z: ia.z,
            };
            k += mass_term(body.inv_mass, row.n) + ia.dot(row.ra);
        }
        if let Some(body) = self.bodies.get(usize::from(row.b)) {
            let ib = body.inv_inertia.mul_vec_fine(row.rb);
            row.ib = Fv {
                x: ib.x,
                y: ib.y,
                z: ib.z,
            };
            k += mass_term(body.inv_mass, row.n) + ib.dot(row.rb);
        }
        for t in self.row_terms(&row) {
            k += t.gain.scale(t.coef);
        }
        let total = k + soft;
        row.eff = if total > Fine::ZERO {
            total.recip()
        } else {
            Fine::ZERO
        };
        row.soft = soft;
        row.target = target;
        row.lo = lo;
        row.hi = hi;
        row.bound = bound;
        row.lambda = Fixed::ZERO;
        let last = self.rows.len() - 1;
        self.rows[last] = row;
        // Warm start inside the bounds the row has now.
        self.refresh_bounds(last);
        let row = self.rows[last];
        let warm = clamp_ordered(warm, row.lo, row.hi);
        if warm != Fixed::ZERO {
            self.rows[last].lambda = warm;
            self.apply(last, warm);
        }
    }

    fn row_terms(&self, row: &Row) -> &[Term] {
        let start = usize::try_from(row.first_term).unwrap_or(usize::MAX);
        let end = start.saturating_add(usize::try_from(row.term_count).unwrap_or(0));
        self.terms.get(start..end).unwrap_or(&[])
    }

    /// The row's present velocity, at 32 fractional bits.
    fn velocity_fine(&self, index: usize) -> Fine {
        let row = &self.rows[index];
        let mut v = Fine::ZERO;
        if let Some(body) = self.bodies.get(usize::from(row.a)) {
            v += body.v.dot(row.n) + body.w.dot(row.ra);
        }
        if let Some(body) = self.bodies.get(usize::from(row.b)) {
            v -= body.v.dot(row.n) + body.w.dot(row.rb);
        }
        for t in self.row_terms(row) {
            // term() checked the index against the matching spin_inv entry.
            v += self.spins[usize::from(t.dof)].scale(t.coef);
        }
        v
    }

    /// The row's present velocity.
    #[cfg(test)]
    pub(crate) fn velocity(&self, index: usize) -> Fixed {
        self.velocity_fine(index).to_fixed()
    }

    /// The velocity of body `slot` at a world point.
    pub(crate) fn point_velocity(&self, slot: u8, point: Vec3) -> Vec3 {
        self.bodies.get(usize::from(slot)).map_or(Vec3::ZERO, |b| {
            b.v.to_vec3() + b.w.to_vec3().cross(point - b.com)
        })
    }

    fn refresh_bounds(&mut self, index: usize) {
        let lambda_of =
            |rows: &[Row], i: u16| rows.get(usize::from(i)).map_or(Fixed::ZERO, |r| r.lambda);
        let row = self.rows[index];
        let half = match row.bound {
            Bound::Fixed => return,
            Bound::Friction { normal, mu } => mu * lambda_of(&self.rows, normal).max(Fixed::ZERO),
            Bound::Resistance {
                normal,
                base,
                per_normal,
            } => base + per_normal * lambda_of(&self.rows, normal).max(Fixed::ZERO),
            Bound::Follow {
                source,
                base,
                per_source,
            } => base + per_source * lambda_of(&self.rows, source).abs(),
        };
        let half = half.max(Fixed::ZERO);
        self.rows[index].lo = -half;
        self.rows[index].hi = half;
    }

    /// Applies impulse `delta` along row `index`.
    fn apply(&mut self, index: usize, delta: Fixed) {
        let row = self.rows[index];
        if let Some(body) = self.bodies.get_mut(usize::from(row.a)) {
            body.v.add_mass_scaled(body.inv_mass, row.n, delta);
            body.w.add_scaled(row.ia, delta);
        }
        if let Some(body) = self.bodies.get_mut(usize::from(row.b)) {
            body.v.add_mass_scaled(body.inv_mass, row.n, -delta);
            body.w.sub_scaled(row.ib, delta);
        }
        let start = usize::try_from(row.first_term).unwrap_or(usize::MAX);
        let end = start.saturating_add(usize::try_from(row.term_count).unwrap_or(0));
        for k in start..end.min(self.terms.len()) {
            let t = self.terms[k];
            self.spins[usize::from(t.dof)] += t.gain.scale(delta);
        }
    }

    /// Runs `iterations` sweeps over the rows in order.
    pub(crate) fn solve(&mut self, iterations: u32) {
        for _ in 0..iterations {
            for index in 0..self.rows.len() {
                self.refresh_bounds(index);
                let row = self.rows[index];
                if row.eff == Fine::ZERO {
                    // Nothing moves this row: it carries its bound as a fixed impulse.
                    continue;
                }
                let error = self.velocity_fine(index) - Fine::from_fixed(row.target)
                    + row.soft.scale(row.lambda);
                let delta = -(row.eff * error).to_fixed();
                let next = clamp_ordered(row.lambda + delta, row.lo, row.hi);
                let applied = next - row.lambda;
                if applied != Fixed::ZERO {
                    self.rows[index].lambda = next;
                    self.apply(index, applied);
                }
            }
        }
    }

    /// The accumulated impulse of row `index`.
    pub(crate) fn lambda(&self, index: u16) -> Fixed {
        self.rows
            .get(usize::from(index))
            .map_or(Fixed::ZERO, |r| r.lambda)
    }

    /// The upper impulse bound row `index` ended the solve with.
    pub(crate) fn bound(&self, index: u16) -> Fixed {
        self.rows
            .get(usize::from(index))
            .map_or(Fixed::ZERO, |r| r.hi.max(r.lo))
    }

    /// The direction of row `index`.
    pub(crate) fn direction(&self, index: u16) -> Vec3 {
        self.rows
            .get(usize::from(index))
            .map_or(Vec3::ZERO, |r| r.n)
    }

    /// The spin velocity of `dof`.
    pub(crate) fn spin(&self, dof: u16) -> Fixed {
        self.spins
            .get(usize::from(dof))
            .map_or(Fixed::ZERO, |w| w.to_fixed())
    }
}

#[cfg(test)]
#[allow(clippy::many_single_char_names)]
mod tests {
    use super::*;

    #[test]
    fn friction_row_stops_a_body_within_its_bound() {
        let mut s = Solver::default();
        let inv = Fine::recip_of(Fixed::from_int(100));
        let inertia = FineMat3::from_diagonal(FineVec3::splat(inv));
        let a = s.add_body(
            Vec3::new(Fixed::ONE, Fixed::ZERO, Fixed::ZERO),
            Vec3::ZERO,
            FineVec3::splat(inv),
            inertia,
            Vec3::ZERO,
        );
        s.start_row(a, NO_BODY, Vec3::ZERO, Vec3::X);
        s.finish_row(
            Fixed::ZERO,
            Fine::ZERO,
            -Fixed::from_int(1000),
            Fixed::from_int(1000),
            Bound::Fixed,
            Fixed::ZERO,
        );
        s.solve(4);
        assert!(s.velocity(0).abs() < Fixed::from_ratio(1, 10_000));
        assert!((s.lambda(0) + Fixed::from_int(100)).abs() < Fixed::from_ratio(1, 100));
        // A small bound only slows it.
        s.clear();
        let a = s.add_body(
            Vec3::new(Fixed::ONE, Fixed::ZERO, Fixed::ZERO),
            Vec3::ZERO,
            FineVec3::splat(inv),
            inertia,
            Vec3::ZERO,
        );
        s.start_row(a, NO_BODY, Vec3::ZERO, Vec3::X);
        s.finish_row(
            Fixed::ZERO,
            Fine::ZERO,
            -Fixed::from_int(10),
            Fixed::from_int(10),
            Bound::Fixed,
            Fixed::ZERO,
        );
        s.solve(4);
        assert_eq!(s.lambda(0), -Fixed::from_int(10));
        assert!((s.velocity(0) - Fixed::from_ratio(9, 10)).abs() < Fixed::from_ratio(1, 1000));
    }

    #[test]
    fn reversed_bounds_do_not_panic() {
        // A description with a negative capacity gives bounds in the wrong order: the row
        // holds within them, whichever way round they are.
        let mut s = Solver::default();
        let spin = s.add_spin(Fixed::from_int(10), Fine::ONE);
        s.start_row(NO_BODY, NO_BODY, Vec3::ZERO, Vec3::ZERO);
        s.term(spin, Fixed::ONE);
        s.finish_row(
            Fixed::ZERO,
            Fine::ZERO,
            Fixed::from_int(2),
            -Fixed::from_int(2),
            Bound::Fixed,
            Fixed::from_int(5),
        );
        s.solve(4);
        assert_eq!(s.lambda(0), -Fixed::from_int(2));
        assert_eq!(s.spin(spin), Fixed::from_int(8));
    }

    #[test]
    fn spin_row_couples_wheel_and_body() {
        // A wheel of radius 0.5 spinning at 10 rad/s on a body at rest: the row equalises
        // tread and ground speed, conserving the coupled momentum.
        let mut s = Solver::default();
        let inv = Fine::recip_of(Fixed::from_int(10));
        let a = s.add_body(
            Vec3::ZERO,
            Vec3::ZERO,
            FineVec3::splat(inv),
            FineMat3::ZERO,
            Vec3::ZERO,
        );
        let wheel = s.add_spin(Fixed::from_int(10), Fine::ONE);
        s.start_row(a, NO_BODY, Vec3::ZERO, Vec3::Z);
        s.term(wheel, -Fixed::HALF);
        s.finish_row(
            Fixed::ZERO,
            Fine::ZERO,
            -Fixed::from_int(1000),
            Fixed::from_int(1000),
            Bound::Fixed,
            Fixed::ZERO,
        );
        s.solve(2);
        let v = s.bodies[0].v.to_vec3().z;
        let w = s.spin(wheel);
        assert!((v - w * Fixed::HALF).abs() < Fixed::from_ratio(1, 1000));
        // Momentum about the contact: m·v·r + I·ω conserved: 10·v·0.5 + ω = 10.
        let l = Fixed::from_int(5) * v + w;
        assert!((l - Fixed::from_int(10)).abs() < Fixed::from_ratio(1, 100));
    }

    #[test]
    fn solver_rejects_excess_slots_and_does_not_accelerate_an_immovable_row() {
        let mut s = Solver::default();
        let zero = FineVec3::splat(Fine::ZERO);
        for i in 0..=NO_BODY {
            assert_eq!(
                s.add_body(
                    Vec3::ZERO,
                    Vec3::ZERO,
                    zero,
                    FineMat3::from_diagonal(zero),
                    Vec3::ZERO
                ),
                i
            );
        }
        assert_eq!(s.bodies.len(), usize::from(NO_BODY));
        let spin = s.add_spin(Fixed::ONE, Fine::ZERO);
        s.term(spin, Fixed::ONE);
        s.finish_row(
            Fixed::ONE,
            Fine::ZERO,
            -Fixed::ONE,
            Fixed::ONE,
            Bound::Fixed,
            Fixed::ZERO,
        );
        assert!(s.rows.is_empty() && s.terms.is_empty());
        s.start_row(0, 1, Vec3::ZERO, Vec3::X);
        s.term(17, Fixed::ONE);
        assert!(s.terms.is_empty());
        s.finish_row(
            Fixed::ONE,
            Fine::ZERO,
            -Fixed::ONE,
            Fixed::ONE,
            Bound::Fixed,
            Fixed::ZERO,
        );
        s.solve(4);
        assert_eq!(s.velocity(0), Fixed::ZERO);
        assert_eq!(s.lambda(0), Fixed::ZERO);
    }
}
