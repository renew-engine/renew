//! Exact solve of one group of joint rows: the dense Cholesky factorisation behind the
//! joint solver.
//!
//! The implicit step of a group of joint rows (spring rows and the soft rows that hold
//! joints together) is one symmetric positive-definite system `(J M⁻¹ Jᵀ + Γ) Δμ = r`.
//! Iterating on it converges slowly exactly where it matters — a light link between heavy
//! ones, a stiff drive on a long chain — and an iteration stopped early leaves forces that
//! do not satisfy the springs' laws, which feeds energy in. The solver therefore factors
//! the matrix of each group once per step (both passes share it) and solves it exactly;
//! the factor is reused for every solve of the step until the group's Jacobians change.
//!
//! Every row has a compliance of at least `2^-LOCK_STIFFEST` of its diagonal, so the matrix
//! is positive definite with a bounded condition even when rows are redundant.
//!
//! Fixed point throughout: the matrix is assembled with 64 fractional bits, scaled by
//! powers of two to a diagonal between ¼ and 1 (so every entry of it and of its Cholesky
//! factor is at most 1 in magnitude), and factored with 62 fractional bits in `i64`
//! entries and `i128` products; the substitutions carry 62 fractional bits too. A pivot
//! that rounding pushes below a floor is raised to it. Anything that would overflow, or a
//! factor larger than [`DIRECT_MAX_FILL`], makes the factor unusable and the caller falls
//! back to conjugate gradients.

use crate::row::{Row, SolverBody};
use renew_fixed::{Fixed, Vec3};

/// Most entries a factor may hold (its envelope). A chain, a rope or a tree of joints of
/// any length stays far below it; only a group whose factor would fill in densely
/// (hundreds of rows all acting on one body) reaches it.
pub(crate) const DIRECT_MAX_FILL: usize = 1 << 17;

/// The floor on a pivot of the scaled matrix, as a power of two (see `factor`).
const PIVOT_FLOOR_BITS: u32 = 24;

/// Fractional bits of the scaled matrix and its factor: entries are at most 1 in magnitude,
/// so they fit an `i64` and every product of two is one widening multiply.
const Q: u32 = 62;
const QI: i32 = 62;
/// Half the bits the scaling takes off a 64-bit matrix entry: `s = 2^(SCALE - t)`.
const SCALE: i32 = 1;

/// The factor of one group in one pass, reused for every solve of the step.
#[derive(Clone, Debug, Default)]
pub(crate) struct DirectFactor {
    /// Built this step (whether or not usable).
    pub built: bool,
    /// Factored successfully.
    pub ok: bool,
    /// The rows in the system (positions into the solver's list of spring rows), ascending:
    /// what the factor was built for.
    pub set: Vec<u32>,
    /// The same rows in elimination order (see [`DirectFactor::order_rows`]).
    pub idx: Vec<u32>,
    /// Scratch of the ordering: (body, row) pairs, row degrees, visit marks, queue.
    pairs: Vec<(u32, u32)>,
    degree: Vec<u32>,
    visited: Vec<bool>,
    queue: Vec<u32>,
    next: Vec<u32>,
    /// Power-of-two scale of each row: its scaled unknown is `2^(t - 1)` times its impulse.
    t: Vec<i32>,
    /// Lower-triangular Cholesky factor, `Q` fractional bits, stored by rows within its
    /// envelope: row `i` holds columns `first[i]..=i` from `start[i]`.
    l: Vec<i64>,
    /// The matrix before factoring, stored like `l`.
    g: Vec<i128>,
    /// Both sides of each row, worked out once per factorisation.
    sides: Vec<[Side; 2]>,
    /// Column of the first entry of each row's envelope: the first earlier row it shares a
    /// body with. A Cholesky factor has no entries left of where the matrix row starts, so
    /// with rows ordered leaves-first along a jointed chain or tree the factor stays small.
    first: Vec<usize>,
    /// Where each row's envelope starts in `l` and `g`.
    start: Vec<usize>,
    /// Right-hand side and solution, `Q` fractional bits.
    x: Vec<i128>,
}

/// Shifts left for positive `by`, right (rounding toward negative infinity) otherwise.
fn shift(v: i128, by: i32) -> Option<i128> {
    if by >= 0 {
        let by = by.unsigned_abs();
        if by >= 127 || (v != 0 && v.unsigned_abs().leading_zeros() <= by) {
            return None;
        }
        Some(v << by)
    } else {
        let by = by.unsigned_abs().min(127);
        Some(v >> by)
    }
}

/// `l · x` for a factor entry `l` and a solution entry `x`, both with `Q` fractional bits,
/// rounded toward negative infinity; `x` may use the whole `i128` range short of overflow.
fn mul_q(l: i64, x: i128) -> Option<i128> {
    let hi = x >> Q;
    let lo = x - (hi << Q);
    let l = i128::from(l);
    l.checked_mul(hi)?.checked_add((l * lo) >> Q)
}

/// `v / d` with `Q` fractional bits for a positive pivot `d` (`Q` fractional bits), rounded
/// toward negative infinity, without forming `v · 2^Q`.
fn div_q(v: i128, d: i64) -> Option<i128> {
    if d <= 0 {
        return None;
    }
    let d = i128::from(d);
    // One wide division when `v · 2^Q` fits, which is nearly always; otherwise quotient and
    // remainder separately.
    if let Some(wide) = v.checked_mul(1 << Q) {
        return Some(wide.div_euclid(d));
    }
    let (q, r) = (v.div_euclid(d), v.rem_euclid(d));
    q.checked_mul(1 << Q)?.checked_add((r << Q) / d)
}

/// Integer square root of a non-negative `i128`.
fn isqrt(v: i128) -> i128 {
    if v <= 0 {
        return 0;
    }
    let v = v.unsigned_abs();
    // Start above the root and fall with Newton steps.
    let mut x: u128 = 1 << (128 - v.leading_zeros()).div_ceil(2);
    loop {
        let next = u128::midpoint(x, v / x);
        if next >= x {
            break;
        }
        x = next;
    }
    i128::try_from(x).unwrap_or(i128::MAX)
}

/// One row's Jacobian on one body, with `M⁻¹ Jᵀ` on that body worked out once.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Side {
    /// Solver slot of the body (0: the immovable body, which couples nothing).
    slot: u32,
    /// Linear and angular Jacobian on this body (the linear part carries the row's sign).
    jac: [i128; 6],
    /// The body's inverse mass and inertia applied to them, 48 fractional bits.
    response: [i128; 6],
}

impl Side {
    fn new(slot: u32, lin: Vec3, ang: Vec3, body: &SolverBody) -> Option<Self> {
        let b = |f: Fixed| i128::from(f.to_bits());
        let jac = [b(lin.x), b(lin.y), b(lin.z), b(ang.x), b(ang.y), b(ang.z)];
        let inv_mass = [body.inv_mass.x.0, body.inv_mass.y.0, body.inv_mass.z.0];
        let mut response = [0i128; 6];
        for k in 0..3 {
            response[k] = jac[k].checked_mul(i128::from(inv_mass[k]))?;
            let mut turn = 0i128;
            for l in 0..3 {
                turn = turn
                    .checked_add(jac[3 + l].checked_mul(i128::from(body.inv_inertia.m[k][l]))?)?;
            }
            response[3 + k] = turn;
        }
        Some(Self {
            slot,
            jac,
            response,
        })
    }

    /// `J_i M⁻¹ J_jᵀ` through this body, 64 fractional bits.
    fn couple(&self, other: &Self) -> Option<i128> {
        let mut sum = 0i128;
        for k in 0..6 {
            sum = sum.checked_add(self.jac[k].checked_mul(other.response[k])?)?;
        }
        Some(sum)
    }
}

/// Both sides of a row (A with the linear part negated, then B).
fn row_sides(row: &Row, bodies: &[SolverBody]) -> Option<[Side; 2]> {
    let a = Side::new(row.a, -row.lin, row.ang_a, bodies.get(row.a as usize)?)?;
    let b = Side::new(row.b, row.lin, row.ang_b, bodies.get(row.b as usize)?)?;
    Some([a, b])
}

/// `J_i M⁻¹ J_jᵀ` in true units (velocity per N·s), 64 fractional bits.
fn coupling(si: &[Side; 2], sj: &[Side; 2]) -> Option<i128> {
    let mut sum = 0i128;
    for a in si {
        if a.slot == 0 {
            continue;
        }
        for b in sj {
            if b.slot == a.slot {
                sum = sum.checked_add(a.couple(b)?)?;
            }
        }
    }
    Some(sum)
}

impl DirectFactor {
    /// Orders, assembles and factors the system of the rows `order[set]` (positions into
    /// `order`, which indexes `rows`).
    pub(crate) fn build(&mut self, rows: &[Row], order: &[u32], bodies: &[SolverBody]) {
        self.built = true;
        self.order_rows(rows, order);
        self.ok = self.factor(rows, order, bodies).is_some();
    }

    /// Puts the rows in reverse Cuthill–McKee order over the graph in which two rows are
    /// neighbours when they act on a common body: breadth first from a row of least degree,
    /// neighbours by increasing degree, then reversed. That keeps the factor's envelope
    /// (and so its cost) close to the smallest a profile can have for a chain or tree of
    /// joints. Ties go by position, so the order is deterministic.
    fn order_rows(&mut self, rows: &[Row], order: &[u32]) {
        let n = self.set.len();
        let body_of = |k: u32| {
            order
                .get(k as usize)
                .and_then(|r| rows.get(*r as usize))
                .map_or([0, 0], |r| [r.a, r.b])
        };
        self.pairs.clear();
        for (i, &k) in self.set.iter().enumerate() {
            for body in body_of(k) {
                if body != 0 {
                    self.pairs.push((body, i as u32));
                }
            }
        }
        self.pairs.sort_unstable();
        // The rows acting on `body`: a range of `pairs`.
        let group = |pairs: &[(u32, u32)], body: u32| {
            let lo = pairs.partition_point(|p| p.0 < body);
            let hi = pairs.partition_point(|p| p.0 <= body);
            lo..hi
        };
        self.degree.clear();
        for &k in &self.set {
            let mut degree = 0u32;
            for body in body_of(k) {
                if body != 0 {
                    degree += group(&self.pairs, body).len() as u32 - 1;
                }
            }
            self.degree.push(degree);
        }
        self.visited.clear();
        self.visited.resize(n, false);
        self.queue.clear();
        while self.queue.len() < n {
            // A new component: start from its unvisited row of least degree.
            let Some(seed) = (0..n)
                .filter(|&i| !self.visited[i])
                .min_by_key(|&i| (self.degree[i], i))
            else {
                break;
            };
            self.visited[seed] = true;
            let mut head = self.queue.len();
            self.queue.push(seed as u32);
            while head < self.queue.len() {
                let v = self.queue[head] as usize;
                head += 1;
                self.next.clear();
                for body in body_of(self.set[v]) {
                    if body == 0 {
                        continue;
                    }
                    for p in group(&self.pairs, body) {
                        let u = self.pairs[p].1 as usize;
                        if !self.visited[u] {
                            self.visited[u] = true;
                            self.next.push(u as u32);
                        }
                    }
                }
                let degree = &self.degree;
                self.next.sort_unstable_by_key(|&u| (degree[u as usize], u));
                self.queue.extend_from_slice(&self.next);
            }
        }
        self.idx.clear();
        self.idx
            .extend(self.queue.iter().rev().map(|&i| self.set[i as usize]));
    }

    fn factor(&mut self, rows: &[Row], order: &[u32], bodies: &[SolverBody]) -> Option<()> {
        let n = self.idx.len();
        if n == 0 {
            return None;
        }
        let row = |i: usize| rows.get(*order.get(*self.idx.get(i)? as usize)? as usize);
        self.t.clear();
        self.sides.clear();
        for i in 0..n {
            self.sides.push(row_sides(row(i)?, bodies)?);
        }
        // The envelope: each row from the first earlier row it shares a body with.
        let shares = |a: &[Side; 2], b: &[Side; 2]| {
            a.iter()
                .any(|s| s.slot != 0 && (s.slot == b[0].slot || s.slot == b[1].slot))
        };
        self.first.clear();
        self.start.clear();
        let mut size = 0usize;
        for i in 0..n {
            let first = (0..i)
                .find(|&j| shares(&self.sides[i], &self.sides[j]))
                .unwrap_or(i);
            self.first.push(first);
            self.start.push(size);
            size += i - first + 1;
        }
        if size > DIRECT_MAX_FILL {
            return None;
        }
        self.l.clear();
        self.l.resize(size, 0);
        self.g.clear();
        self.g.resize(size, 0);
        let at = |first: &[usize], start: &[usize], i: usize, k: usize| start[i] + k - first[i];
        // Diagonal first, for the scales.
        for i in 0..n {
            let r = row(i)?;
            let d = coupling(&self.sides[i], &self.sides[i])?
                .checked_add(i128::from(r.gamma.0).checked_mul(1 << 32)?)?;
            if d <= 0 {
                return None;
            }
            // The smallest `t` with `d / 4^t` below 2^Q: the scaled diagonal is in [¼, 1).
            let excess = i32::try_from(128 - d.leading_zeros()).ok()? - QI;
            self.t.push(excess.div_euclid(2) + excess.rem_euclid(2));
            let diagonal = at(&self.first, &self.start, i, i);
            self.g[diagonal] = shift(d, -2 * excess.div_euclid(2) - 2 * excess.rem_euclid(2))?;
        }
        for i in 0..n {
            let si = self.sides[i];
            for j in self.first[i]..i {
                let sj = &self.sides[j];
                if shares(&si, sj) {
                    let g = shift(coupling(&si, sj)?, -(self.t[i] + self.t[j]))?;
                    self.g[at(&self.first, &self.start, i, j)] = g;
                }
            }
        }
        // In-place Cholesky: lower triangle becomes L with Ĝ = L Lᵀ, inside the envelope.
        //
        // Every row carries a compliance of at least 2^-LOCK_STIFFEST of its diagonal (see
        // `Row::equality`), so the smallest eigenvalue of the scaled matrix, and with it every
        // pivot, is at least about 2^-(LOCK_STIFFEST + 2) in exact arithmetic. A pivot that
        // rounding has pushed below a floor well under that is raised to the floor: the
        // factor is then that of a matrix differing from the true one by a tiny positive
        // diagonal, still positive definite, and its solution stays bounded.
        let floor = 1i128 << (Q - PIVOT_FLOOR_BITS);
        let wide = |a: i64, b: i64| (i128::from(a) * i128::from(b)) >> Q;
        for j in 0..n {
            let row_j = self.start[j] - self.first[j];
            let mut s = self.g[row_j + j];
            for k in self.first[j]..j {
                let v = self.l[row_j + k];
                s -= wide(v, v);
            }
            if s < floor {
                s = floor;
            }
            let pivot = isqrt(s.checked_mul(1 << Q)?);
            let pivot_narrow = i64::try_from(pivot).ok()?;
            if pivot <= 0 {
                return None;
            }
            self.l[row_j + j] = pivot_narrow;
            for i in (j + 1)..n {
                if self.first[i] > j {
                    continue;
                }
                let row_i = self.start[i] - self.first[i];
                let mut v = self.g[row_i + j];
                for k in self.first[i].max(self.first[j])..j {
                    v -= wide(self.l[row_i + k], self.l[row_j + k]);
                }
                self.l[row_i + j] = i64::try_from(v.checked_mul(1 << Q)? / pivot).ok()?;
            }
        }
        Some(())
    }

    /// Solves for the impulse change of each row given its velocity residual `residual[i]`
    /// (m/s or rad/s, same order as `idx`), writing it into `out[i]` in the row's own
    /// impulse unit (see `Row::shift`). `None` if a number left the representable range.
    pub(crate) fn solve(
        &mut self,
        rows: &[Row],
        order: &[u32],
        residual: &[Fixed],
        out: &mut [Fixed],
    ) -> Option<()> {
        let n = self.idx.len();
        if !self.ok || residual.len() < n || out.len() < n {
            return None;
        }
        // The unknowns are carried with as many fractional bits as the factor (`Q`): a
        // substitution through a few hundred coupled rows amplifies the rounding of every
        // step, and at 32 fractional bits that left a dense group's solve wrong by a few
        // parts in ten thousand, enough to feed energy in.
        self.x.clear();
        for i in 0..n {
            // Scaled right-hand side, `Q` fractional bits.
            self.x.push(shift(
                i128::from(residual[i].to_bits()),
                QI - 16 + SCALE - self.t[i],
            )?);
        }
        // Forward: L y = r̂, row by row.
        for i in 0..n {
            let row_i = self.start[i] - self.first[i];
            let mut v = self.x[i];
            for k in self.first[i]..i {
                v = v.checked_sub(mul_q(self.l[row_i + k], self.x[k])?)?;
            }
            self.x[i] = div_q(v, self.l[row_i + i])?;
        }
        // Backward: Lᵀ x = y, column by column, so only the envelope is visited.
        for i in (0..n).rev() {
            let row_i = self.start[i] - self.first[i];
            let xi = div_q(self.x[i], self.l[row_i + i])?;
            self.x[i] = xi;
            for k in self.first[i]..i {
                self.x[k] = self.x[k].checked_sub(mul_q(self.l[row_i + k], xi)?)?;
            }
        }
        for i in 0..n {
            let r = rows.get(*order.get(*self.idx.get(i)? as usize)? as usize)?;
            // Impulse in N·s with 32 fractional bits, then in the row's unit (Q16 of 2^-shift).
            let fine = shift(self.x[i], SCALE - self.t[i] - (QI - 32))?;
            let unit = shift(fine, i32::from(r.shift) - 16)?;
            out[i] = Fixed::from_bits(i64::try_from(unit).ok()?);
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::{Q, div_q, isqrt, shift};

    #[test]
    fn shifts_and_divisions_that_would_overflow_report_it() {
        assert_eq!(shift(3, 4), Some(48));
        assert_eq!(shift(-48, -4), Some(-3));
        assert_eq!(shift(-1, -4), Some(-1), "rounds toward negative infinity");
        assert_eq!(shift(1 << 100, 40), None, "past 127 bits");
        assert_eq!(shift(1, 127), None);
        assert_eq!(shift(0, 126), Some(0));
        let half = 1i64 << (Q - 1);
        assert_eq!(
            div_q(i128::from(half) * 3, half),
            Some(i128::from(half) * 6),
            "1.5 / 0.5 = 3"
        );
        assert_eq!(div_q(1, 0), None, "no pivot");
        assert_eq!(div_q(1, -half), None);
    }

    #[test]
    fn integer_square_root_is_exact_on_squares_and_floors_otherwise() {
        for v in [
            0i128,
            1,
            2,
            3,
            4,
            15,
            16,
            17,
            1 << 60,
            (1 << 60) + 1,
            99_999_999_999_999_999,
        ] {
            let r = isqrt(v);
            assert!(r * r <= v && (r + 1) * (r + 1) > v, "{v} -> {r}");
        }
        let big = (1i128 << 120) + 12345;
        let r = isqrt(big);
        assert!(r * r <= big && (r + 1) * (r + 1) > big);
    }
}
