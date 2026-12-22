//! Exact solve of one group of joint rows: the direct factorisations behind the joint solver.
//!
//! The implicit step of a group of joint rows (spring rows and the soft rows that hold
//! joints together) is one symmetric positive-definite system `(J W Jᵀ + Γ) Δλ = r`, with
//! `W` the bodies' inverse masses and world inverse inertias and `Γ` the rows' compliances.
//! Iterating on it converges slowly exactly where it matters — a light link between heavy
//! ones, a stiff drive on a long chain — and an iteration stopped early leaves forces that
//! do not satisfy the springs' laws, which feeds energy in. The solver therefore factors
//! the matrix of each group once per step (both passes share it) and solves it exactly;
//! the factor is reused for every solve of the step until the group's Jacobians change.
//!
//! Every row has a compliance of at least `2^-LOCK_STIFFEST` of its diagonal, so the matrix
//! is positive definite with a bounded condition even when rows are redundant.
//!
//! # Two factorisations
//!
//! - **Envelope** (row space). The matrix is assembled over the rows and factored by an
//!   envelope (profile) Cholesky after a reverse Cuthill–McKee order. Two rows couple when
//!   they share a body, so along a chain, a rope or a small tree the matrix is banded and
//!   this is as cheap as a factor gets. But every row on one body couples with every other
//!   row on it, so a body carrying many joints (a hub with many children, a base with many
//!   welded parts) makes the matrix dense and the cost cubic in the rows.
//! - **Sparse** (body space). The same system written over bodies and rows, the
//!   quasi-definite matrix `[ -W  W Jᵀ ; J W  Γ ]` with one unknown per free axis of each
//!   body and one per row. Eliminating every body unknown first gives back the row-space
//!   matrix; eliminating a leaf body, then its joint's rows, then the next body gives no
//!   fill at all on a tree. The order is a minimum-degree order on the graph of bodies and
//!   rows (ties by index), with one rule: a row is eliminated only after one of its bodies,
//!   so a row pivot is never its bare compliance. A body eliminated before all of its rows
//!   is folded straight into the row block (that is exactly what eliminating it does), so
//!   only bodies some row precedes remain unknowns. The factor is `L D Lᵀ` with a negative
//!   pivot on every body unknown and a positive one on every row, computed row by row along
//!   the elimination tree, so its cost follows the joint graph: linear in the joints on any
//!   tree, modest fill on closed loops and welded grids.
//!
//! Which one a group uses is decided from its structure alone (the rows, the bodies they act
//! on and which axes of each body are free): the estimated work of factoring once and
//! solving a few times, envelope against sparse. The analysis behind that choice (both
//! orders, the sparse factor's pattern) is kept and reused for as long as the group's
//! structure stays the same, so a rebuild after the Jacobians change costs only the
//! numeric factorisation. A group whose envelope is a narrow band (a rope, a chain of
//! simple joints) skips the sparse analysis altogether. If the chosen factor cannot be
//! formed in range, the other one is tried; if neither can, the caller falls back to
//! conjugate gradients.
//!
//! # Fixed point
//!
//! Both paths work with 64 or more fractional bits of the true matrix and scale each
//! unknown by a power of two so its diagonal lies between ¼ and 1; every entry is then at
//! most 1 in magnitude (Cauchy–Schwarz on `J W Jᵀ`, `W Jᵀ` and `W`).
//!
//! - The envelope factor is a Cholesky factor with 62 fractional bits in `i64` entries and
//!   `i128` products; the substitutions carry 62 fractional bits too. A pivot that rounding
//!   pushes below a floor is raised to it.
//! - The sparse factor rescales each unknown once more as it is eliminated, by the power of
//!   two that brings its pivot between ¼ and 1 (body pivots grow when a row is eliminated
//!   before them). Its unit-triangular entries carry 48 fractional bits in `i64`, its
//!   pivots are kept as reciprocals with 60, and the work in progress (the row being
//!   eliminated, the right-hand side) is held in `i128` with 62. Pivots below the same
//!   floor are raised to it (rows) or lowered to minus it (bodies).
//!
//! Anything that would overflow, or a factor larger than [`DIRECT_MAX_FILL`], makes that
//! factor unusable.

use crate::row::{Row, SolverBody};
use renew_fixed::{Fixed, Vec3};
use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// Most entries a factor may hold (its envelope, or the sparse factor's nonzeros). A chain,
/// a rope or a tree of joints of any length stays far below it; only a group whose factor
/// would fill in densely (hundreds of rows all coupled with each other) reaches it.
pub(crate) const DIRECT_MAX_FILL: usize = 1 << 17;

/// Most entries a sparse factor may hold. Its cost follows its fill, not a dense square, so it
/// may grow larger than an envelope before conjugate gradients (which carry no stability
/// guarantee) are a better choice: a welded grid of a few hundred pieces stays within it.
pub(crate) const SPARSE_MAX_FILL: usize = 1 << 20;

/// The floor on a pivot of the scaled matrix, as a power of two (see `Envelope::factor`).
const PIVOT_FLOOR_BITS: u32 = 24;

/// Fractional bits of the scaled matrix and its factor: entries are at most 1 in magnitude,
/// so they fit an `i64` and every product of two is one widening multiply.
const Q: u32 = 62;
/// [`Q`] as a shift count.
const QI: i32 = 62;
/// Half the bits the scaling takes off a 64-bit matrix entry: `s = 2^(SCALE - t)`.
const SCALE: i32 = 1;

/// Fractional bits of the sparse factor's unit-triangular entries. They are bounded by the
/// ratio of a row's off-diagonal to its pivot (at most about `2^(PIVOT_FLOOR_BITS / 2)`),
/// so they get the headroom an `i64` leaves above that.
const QL: u32 = 48;
/// Fractional bits of the sparse factor's reciprocal pivots (pivots lie between ¼ and 1 in
/// magnitude, so their reciprocals between 1 and 4).
const QR: u32 = 60;

/// "No body" in the sparse path's tables, and "not placed" in its orders.
const NONE: u32 = u32::MAX;
/// Tag of a body unknown in the sparse path's list of unknowns (`BODY | body << 3 | axis`);
/// a row unknown is the row's index.
const BODY: u32 = 1 << 31;
/// Words per row in the structural key: body A, body B, and the free axes of each.
const KEY: usize = 3;

/// Solves expected per factorisation, for weighing a factor's size against its cost to build.
const SOLVES_PER_BUILD: u64 = 4;
/// Cost of one step of the sparse factor's loops relative to one of the envelope's (indexed
/// access, 128-bit work in progress).
const SPARSE_STEP_COST: u64 = 2;
/// Envelope work per row up to which a group is a narrow band (a rope, a chain of simple
/// joints) and the sparse factor is not analysed at all: carrying every free axis of every
/// body that stays an unknown, the sparse factor of such a group costs more than this per
/// row (about twice as much on a rope). The analysis is then done only if the envelope
/// factor fails.
const NARROW_BAND_WORK: u64 = 64;

/// Which factorisation a group uses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Method {
    /// Row-space envelope Cholesky.
    #[default]
    Envelope,
    /// Body-space sparse `L D Lᵀ`.
    Sparse,
}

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
    /// The same rows in the order [`DirectFactor::solve`] takes its residuals and writes its
    /// results: elimination order for the envelope factor, `set` for the sparse one.
    pub idx: Vec<u32>,
    /// The factorisation the last successful build made.
    method: Method,
    /// The factorisation the analysis prefers for the current structure.
    prefer: Method,
    /// Whether `key` describes a finished analysis.
    analysed: bool,
    /// Whether the sparse factor has been analysed for `key` (it is skipped for a narrow
    /// band, see [`NARROW_BAND_WORK`]).
    sparse_analysed: bool,
    /// Structure of the analysed group: per row (in `set` order) its two body slots and the
    /// free axes of each (see [`coupled_axes`]).
    key: Vec<u32>,
    /// The key of the group being built, compared against `key`.
    next_key: Vec<u32>,
    /// The row-space envelope factor.
    envelope: Envelope,
    /// The body-space sparse factor.
    sparse: Sparse,
    /// Right-hand side and solution of a solve, 62 fractional bits.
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
    // One widening multiply when `x` fits an `i64`, which is nearly always.
    if let Ok(x) = i64::try_from(x) {
        return Some((i128::from(l) * i128::from(x)) >> Q);
    }
    let hi = x >> Q;
    let lo = x - (hi << Q);
    let l = i128::from(l);
    l.checked_mul(hi)?.checked_add((l * lo) >> Q)
}

/// `a · b / 2^s` rounded toward negative infinity, for any `a`, `b` whose result fits
/// (`s` at most 63). One widening multiply when both fit an `i64`, otherwise in pieces.
fn mul_shr(a: i128, b: i128, s: u32) -> Option<i128> {
    if let (Ok(a64), Ok(b64)) = (i64::try_from(a), i64::try_from(b)) {
        return Some((i128::from(a64) * i128::from(b64)) >> s);
    }
    // a·b / 2^s = a·bh + ah·bl + al·bl / 2^s, with b = bh·2^s + bl, a = ah·2^s + al and
    // 0 <= al, bl < 2^s, so the last product cannot overflow.
    let bh = b >> s;
    let bl = b - (bh << s);
    let ah = a >> s;
    let al = a - (ah << s);
    a.checked_mul(bh)?
        .checked_add(ah.checked_mul(bl)?)?
        .checked_add((al * bl) >> s)
}

/// The reciprocal of a positive pivot `p` with `Q` fractional bits, as `(r, s)` such that
/// `x / p` (with `Q` fractional bits) is `x r / 2^s`: `r = 2^(Q + s) / p` with 62 significant
/// bits, so it fits an `i64` and a product with an `i64` is one widening multiply.
fn reciprocal(p: i128) -> Option<(i64, u32)> {
    if p <= 0 {
        return None;
    }
    // With `p` in [2^(b-1), 2^b), `2^(Q + s) / p` lies in (2^61, 2^62] for s = 61 + b - Q.
    let bits = 128 - p.leading_zeros();
    let s = (61 + bits).checked_sub(Q)?;
    let r = (1i128 << (Q + s)) / p;
    Some((i64::try_from(r).ok()?, s))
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

/// Number of significant bits of `|v|`.
fn bit_len(v: i128) -> i32 {
    // At most 128, so the conversion cannot fail.
    i32::try_from(128 - v.unsigned_abs().leading_zeros()).unwrap_or(128)
}

/// The power-of-two scale exponent `t` of an unknown whose diagonal is `d` with `Q + 2 + extra`
/// fractional bits: `d >> (2t + extra)` lies between ¼ and 1 with `Q` fractional bits.
fn scale_exponent(d: i128, extra: i32) -> i32 {
    let excess = bit_len(d) - extra - QI;
    excess.div_euclid(2) + excess.rem_euclid(2)
}

/// One row's Jacobian on one body, with `W Jᵀ` on that body worked out once.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Side {
    /// Solver slot of the body (0: the immovable body, which couples nothing).
    slot: u32,
    /// Linear and angular Jacobian on this body (the linear part carries the row's sign).
    jac: [i128; 6],
    /// The body's inverse mass and inertia applied to them, 48 fractional bits (for the
    /// sparse path, twice that: see [`Side::symmetric`]).
    response: [i128; 6],
}

/// The body's inverse mass per world axis, 32 fractional bits.
fn inv_mass(body: &SolverBody) -> [i64; 3] {
    [body.inv_mass.x.0, body.inv_mass.y.0, body.inv_mass.z.0]
}

/// Entry `(c, d)` of `W + Wᵀ` for a body, over its axes 0..6 (linear x, y, z, angular x, y,
/// z), restricted to the axes in `mask` (zero outside them); 32 fractional bits.
fn w_twice(body: &SolverBody, mask: u8, c: usize, d: usize) -> i128 {
    if mask & (1 << c) == 0 || mask & (1 << d) == 0 {
        return 0;
    }
    match (c < 3, d < 3) {
        (true, true) if c == d => 2 * i128::from(inv_mass(body)[c]),
        (false, false) => {
            let m = &body.inv_inertia.m;
            i128::from(m[c - 3][d - 3]) + i128::from(m[d - 3][c - 3])
        }
        _ => 0,
    }
}

impl Side {
    /// The side of a row on `body` (solver slot `slot`) with Jacobian `lin`, `ang`, and its
    /// response `W Jᵀ` with 48 fractional bits, as the envelope factor uses it.
    fn new(slot: u32, lin: Vec3, ang: Vec3, body: &SolverBody) -> Option<Self> {
        let b = |f: Fixed| i128::from(f.to_bits());
        let jac = [b(lin.x), b(lin.y), b(lin.z), b(ang.x), b(ang.y), b(ang.z)];
        let inv_mass = inv_mass(body);
        let mut response = [0i128; 6];
        // Products of two 64-bit values: exact in an i128, only their sums can overflow.
        for k in 0..3 {
            response[k] = jac[k] * i128::from(inv_mass[k]);
            let mut turn = 0i128;
            for l in 0..3 {
                turn = turn.checked_add(jac[3 + l] * i128::from(body.inv_inertia.m[k][l]))?;
            }
            response[3 + k] = turn;
        }
        Some(Self {
            slot,
            jac,
            response,
        })
    }

    /// The side for the sparse path: the response is `(W + Wᵀ) Jᵀ` over the body's axes in
    /// `mask` (48 fractional bits of twice `W Jᵀ`), so that every coupling the path forms
    /// uses one symmetric `W` exactly, whatever the rounding of the world inertia.
    fn symmetric(slot: u32, lin: Vec3, ang: Vec3, body: &SolverBody, mask: u8) -> Option<Self> {
        let b = |f: Fixed| i128::from(f.to_bits());
        let jac = [b(lin.x), b(lin.y), b(lin.z), b(ang.x), b(ang.y), b(ang.z)];
        let mut response = [0i128; 6];
        if mask != 0 {
            for (c, out) in response.iter_mut().enumerate() {
                let mut sum = 0i128;
                for (d, j) in jac.iter().enumerate() {
                    let w = w_twice(body, mask, c, d);
                    if w != 0 {
                        sum = sum.checked_add(j.checked_mul(w)?)?;
                    }
                }
                *out = sum;
            }
        }
        Some(Self {
            slot,
            jac,
            response,
        })
    }

    /// `J_i W J_jᵀ` through this body, 64 fractional bits (65 for sparse-path sides).
    fn couple(&self, other: &Self) -> Option<i128> {
        let mut sum = 0i128;
        for k in 0..6 {
            // `jac` holds 64-bit values; a response that also fits 64 bits (nearly always)
            // makes an exact widening product, and only the rest need the checked one.
            let r = other.response[k];
            let term = if i64::try_from(r).is_ok() {
                self.jac[k] * r
            } else {
                self.jac[k].checked_mul(r)?
            };
            sum = sum.checked_add(term)?;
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

/// The axes a row may act on through body `slot`, as a mask over 0..6 (linear x, y, z,
/// angular x, y, z): every axis the body is free to move along or turn about. Zero for the
/// immovable body. `None` for a slot with no body.
///
/// This is the structure the sparse factor is analysed for, and it deliberately ignores
/// the row's Jacobian: a lever arm that lines up with a row's direction, or a small
/// decoupling term that rounds to nothing, gives an exact zero in the Jacobian for a step
/// or two, and a structure that followed those would change (and be analysed again) step
/// after step. A coupling the mask admits may be zero in a given step; it is then an
/// explicit zero in the factor.
fn coupled_axes(slot: u32, bodies: &[SolverBody]) -> Option<u8> {
    let body = bodies.get(slot as usize)?;
    if slot == 0 {
        return Some(0);
    }
    let mut mask = 0u8;
    for (c, inv) in inv_mass(body).into_iter().enumerate() {
        if inv > 0 {
            mask |= 1 << c;
        }
        if body.inv_inertia.m[c][c] > 0 {
            mask |= 8 << c;
        }
    }
    Some(mask)
}

impl DirectFactor {
    /// Orders, assembles and factors the system of the rows `order[set]` (positions into
    /// `order`, which indexes `rows`), with whichever factorisation suits its structure.
    pub(crate) fn build(&mut self, rows: &[Row], order: &[u32], bodies: &[SolverBody]) {
        self.build_with(rows, order, bodies, None);
    }

    /// [`DirectFactor::build`], restricted to one factorisation when `only` names one.
    fn build_with(
        &mut self,
        rows: &[Row],
        order: &[u32],
        bodies: &[SolverBody],
        only: Option<Method>,
    ) {
        self.built = true;
        self.ok = false;
        if !self.analyse(rows, order, bodies) {
            return;
        }
        let other = match self.prefer {
            Method::Envelope => Method::Sparse,
            Method::Sparse => Method::Envelope,
        };
        for method in [self.prefer, other] {
            if only.is_some_and(|m| m != method) {
                continue;
            }
            self.idx.clear();
            let done = match method {
                Method::Envelope if self.envelope.fits => {
                    let set = &self.set;
                    self.idx.extend(
                        self.envelope
                            .perm
                            .iter()
                            .filter_map(|&i| set.get(i as usize)),
                    );
                    self.envelope
                        .factor(rows, order, &self.idx, bodies)
                        .is_some()
                }
                Method::Sparse => {
                    if !self.sparse_analysed {
                        self.sparse.analyse(&self.key);
                        self.sparse_analysed = true;
                    }
                    self.idx.extend_from_slice(&self.set);
                    self.sparse.fits && self.sparse.factor(rows, order, &self.set, bodies).is_some()
                }
                Method::Envelope => false,
            };
            if done {
                self.method = method;
                self.ok = true;
                return;
            }
        }
    }

    /// Computes the group's structural key and, unless it equals the one analysed last,
    /// analyses the structure for both factorisations and picks the cheaper. `false` if
    /// the group is empty or names a row or body that does not exist.
    fn analyse(&mut self, rows: &[Row], order: &[u32], bodies: &[SolverBody]) -> bool {
        if self.set.is_empty() {
            return false;
        }
        self.next_key.clear();
        for &k in &self.set {
            let Some(row) = order.get(k as usize).and_then(|&r| rows.get(r as usize)) else {
                return false;
            };
            let (Some(a), Some(b)) = (coupled_axes(row.a, bodies), coupled_axes(row.b, bodies))
            else {
                return false;
            };
            self.next_key
                .extend_from_slice(&[row.a, row.b, u32::from(a) | (u32::from(b) << 8)]);
        }
        if self.analysed && self.key == self.next_key {
            return true;
        }
        std::mem::swap(&mut self.key, &mut self.next_key);
        self.envelope.analyse(&self.key);
        let narrow = self.envelope.fits
            && self.envelope.work <= NARROW_BAND_WORK.saturating_mul(self.set.len() as u64);
        self.sparse_analysed = !narrow;
        self.prefer = if narrow {
            Method::Envelope
        } else {
            self.sparse.analyse(&self.key);
            if self.sparse.fits && (!self.envelope.fits || self.sparse.work < self.envelope.work) {
                Method::Sparse
            } else {
                Method::Envelope
            }
        };
        self.analysed = true;
        true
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
        match self.method {
            Method::Envelope => {
                self.envelope
                    .solve(rows, order, &self.idx, residual, out, &mut self.x)
            }
            Method::Sparse => self
                .sparse
                .solve(rows, order, &self.idx, residual, out, &mut self.x),
        }
    }
}

/// The row-space envelope Cholesky factor (see the module docs).
#[derive(Clone, Debug, Default)]
struct Envelope {
    /// The envelope is within [`DIRECT_MAX_FILL`].
    fits: bool,
    /// Estimated work of one factorisation and [`SOLVES_PER_BUILD`] solves.
    work: u64,
    /// The rows in elimination order, as indices into the key (and `set`).
    perm: Vec<u32>,
    /// Ordering scratch: (body, row) pairs sorted by body.
    pairs: Vec<(u32, u32)>,
    /// Ordering scratch: how many rows each row shares a body with.
    degree: Vec<u32>,
    /// Ordering scratch: rows already queued.
    visited: Vec<bool>,
    /// Ordering scratch: the breadth-first queue (the order, reversed, when done).
    queue: Vec<u32>,
    /// Ordering scratch: the unvisited neighbours of the row being expanded.
    next: Vec<u32>,
    /// Envelope scratch: the place of each row in the order.
    place: Vec<u32>,
    /// Envelope scratch: for each entry of `pairs`, the earliest place among its body's rows.
    body_first: Vec<u32>,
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
    /// Entries in the envelope.
    size: usize,
    /// The reciprocal of each diagonal entry of `l` as `(r, s)` with `x / l_ii = x r / 2^s`
    /// (`Q` fractional bits on both sides), `r` below 2^63: divisions by a pivot, in the
    /// factorisation and in every substitution, are one widening multiplication instead (a
    /// wide division costs tens of them, and a substitution makes two per row).
    rinv: Vec<(i64, u32)>,
}

impl Envelope {
    /// Orders the rows of the structure `key` (see [`DirectFactor::key`]) and works out the
    /// envelope of their factor and its cost.
    fn analyse(&mut self, key: &[u32]) {
        self.order(key);
        let n = self.perm.len();
        let body_of = |i: u32| {
            let i = i as usize * KEY;
            [key[i], key[i + 1]]
        };
        // The envelope: each row from the first earlier row it shares a body with, which is
        // the earliest place any of its bodies' rows takes in the order.
        self.place.clear();
        self.place.resize(n, 0);
        for (at, &r) in self.perm.iter().enumerate() {
            self.place[r as usize] = at as u32;
        }
        self.body_first.clear();
        self.body_first.resize(self.pairs.len(), 0);
        let mut lo = 0;
        while lo < self.pairs.len() {
            let body = self.pairs[lo].0;
            let hi = lo + self.pairs[lo..].partition_point(|p| p.0 == body);
            let first = self.pairs[lo..hi]
                .iter()
                .map(|p| self.place[p.1 as usize])
                .min()
                .unwrap_or(0);
            self.body_first[lo..hi].fill(first);
            lo = hi;
        }
        self.first.clear();
        self.start.clear();
        let mut size = 0usize;
        for i in 0..n {
            let mut first = i;
            for body in body_of(self.perm[i]) {
                if body != 0 {
                    let q = self.pairs.partition_point(|p| p.0 < body);
                    first = first.min(self.body_first[q] as usize);
                }
            }
            self.first.push(first);
            self.start.push(size);
            size += i - first + 1;
        }
        self.size = size;
        self.fits = size <= DIRECT_MAX_FILL;
        self.work = u64::MAX;
        if self.fits {
            // Each entry (i, j) of the factor is an inner product over the columns both rows'
            // envelopes cover; each solve visits every entry twice.
            let mut work = 0u64;
            for i in 0..n {
                for j in self.first[i]..=i {
                    work += (j - self.first[i].max(self.first[j]) + 1) as u64;
                }
            }
            self.work = work + 2 * SOLVES_PER_BUILD * size as u64;
        }
    }

    /// Puts the rows in reverse Cuthill–McKee order over the graph in which two rows are
    /// neighbours when they act on a common body: breadth first from a row of least degree,
    /// neighbours by increasing degree, then reversed. That keeps the factor's envelope
    /// (and so its cost) close to the smallest a profile can have for a chain or tree of
    /// joints. Ties go by position, so the order is deterministic.
    fn order(&mut self, key: &[u32]) {
        let n = key.len() / KEY;
        let body_of = |i: usize| [key[i * KEY], key[i * KEY + 1]];
        self.pairs.clear();
        for i in 0..n {
            for body in body_of(i) {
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
        for i in 0..n {
            let mut degree = 0u32;
            for body in body_of(i) {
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
                for body in body_of(v) {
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
        self.perm.clear();
        self.perm.extend(self.queue.iter().rev());
    }

    /// Assembles and factors the rows `idx` (in elimination order) within the envelope the
    /// analysis worked out.
    fn factor(
        &mut self,
        rows: &[Row],
        order: &[u32],
        idx: &[u32],
        bodies: &[SolverBody],
    ) -> Option<()> {
        let n = idx.len();
        if n == 0 || n != self.first.len() {
            return None;
        }
        let row = |i: usize| rows.get(*order.get(*idx.get(i)? as usize)? as usize);
        self.t.clear();
        self.sides.clear();
        for i in 0..n {
            self.sides.push(row_sides(row(i)?, bodies)?);
        }
        let shares = |a: &[Side; 2], b: &[Side; 2]| {
            a.iter()
                .any(|s| s.slot != 0 && (s.slot == b[0].slot || s.slot == b[1].slot))
        };
        let size = self.size;
        self.l.clear();
        self.l.resize(size, 0);
        self.g.clear();
        self.g.resize(size, 0);
        self.rinv.clear();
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
            let excess = bit_len(d) - QI;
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
            let (reciprocal, out) = reciprocal(pivot)?;
            self.rinv.push((reciprocal, out));
            for i in (j + 1)..n {
                if self.first[i] > j {
                    continue;
                }
                let row_i = self.start[i] - self.first[i];
                let mut v = self.g[row_i + j];
                for k in self.first[i].max(self.first[j])..j {
                    v -= wide(self.l[row_i + k], self.l[row_j + k]);
                }
                self.l[row_i + j] = i64::try_from(mul_shr(v, i128::from(reciprocal), out)?).ok()?;
            }
        }
        Some(())
    }

    /// Forward and backward substitution through the envelope factor (see
    /// [`DirectFactor::solve`]); `x` is scratch.
    fn solve(
        &self,
        rows: &[Row],
        order: &[u32],
        idx: &[u32],
        residual: &[Fixed],
        out: &mut [Fixed],
        x: &mut Vec<i128>,
    ) -> Option<()> {
        let n = idx.len();
        if self.t.len() != n || self.rinv.len() != n {
            return None;
        }
        // The unknowns are carried with as many fractional bits as the factor (`Q`): a
        // substitution through a few hundred coupled rows amplifies the rounding of every
        // step, and at 32 fractional bits that left a dense group's solve wrong by a few
        // parts in ten thousand, enough to feed energy in.
        x.clear();
        for i in 0..n {
            // Scaled right-hand side, `Q` fractional bits.
            x.push(shift(
                i128::from(residual[i].to_bits()),
                QI - 16 + SCALE - self.t[i],
            )?);
        }
        // Forward: L y = r̂, row by row.
        for i in 0..n {
            let row_i = self.start[i] - self.first[i];
            let mut v = x[i];
            for k in self.first[i]..i {
                v = v.checked_sub(mul_q(self.l[row_i + k], x[k])?)?;
            }
            let (r, out) = self.rinv[i];
            x[i] = mul_shr(v, i128::from(r), out)?;
        }
        // Backward: Lᵀ x = y, column by column, so only the envelope is visited.
        for i in (0..n).rev() {
            let row_i = self.start[i] - self.first[i];
            let (r, out) = self.rinv[i];
            let xi = mul_shr(x[i], i128::from(r), out)?;
            x[i] = xi;
            for k in self.first[i]..i {
                x[k] = x[k].checked_sub(mul_q(self.l[row_i + k], xi)?)?;
            }
        }
        for i in 0..n {
            let r = rows.get(*order.get(*idx.get(i)? as usize)? as usize)?;
            // Impulse in N·s with 32 fractional bits, then in the row's unit (Q16 of 2^-shift).
            let fine = shift(x[i], SCALE - self.t[i] - (QI - 32))?;
            let unit = shift(fine, i32::from(r.shift) - 16)?;
            out[i] = Fixed::from_bits(i64::try_from(unit).ok()?);
        }
        Some(())
    }
}

/// The body-space sparse `L D Lᵀ` factor (see the module docs).
///
/// Unknowns are numbered in elimination order; unknown `k` is a row (its index into the
/// key) or a body axis (`BODY | body << 3 | axis`). The analysis fixes the matrix pattern
/// (`ap`/`ai`), the elimination tree, the pattern of every row of `L` in the order the
/// factor visits it (`rp`/`rc`, with each entry's place in the column store `rpos`) and the
/// column store itself (`lp`/`li`). The factorisation fills `ax`, `lx` and the pivots.
#[derive(Clone, Debug, Default)]
struct Sparse {
    /// The analysis succeeded and the factor is within [`SPARSE_MAX_FILL`].
    fits: bool,
    /// Estimated work of one factorisation and [`SOLVES_PER_BUILD`] solves, in envelope steps.
    work: u64,
    /// Rows in the group.
    n: usize,
    /// Solver slot of each body of the group (ascending): the body's index is its place here.
    slots: Vec<u32>,
    /// Body of each side of each row, or [`NONE`] when that side's body is immovable or has
    /// no free axis.
    row_body: Vec<[u32; 2]>,
    /// Axes each side of each row may act on (see [`coupled_axes`]).
    row_mask: Vec<[u8; 2]>,
    /// Axes of each body some row may act on: its unknowns when it is not folded in.
    body_mask: Vec<u8>,
    /// Where each body's rows start in `body_rows` (one more entry than bodies).
    body_rows_at: Vec<u32>,
    /// The rows acting on each body, body after body, ascending.
    body_rows: Vec<u32>,
    /// Bodies eliminated before all their rows, folded into the row block.
    folded: Vec<bool>,
    /// Rows and bodies in elimination order (rows are nodes `0..n`, bodies `n..`).
    nodes: Vec<u32>,
    /// Place of each node in `nodes`.
    node_at: Vec<u32>,
    /// The unknowns in elimination order.
    unknowns: Vec<u32>,
    /// Place of each row's unknown in `unknowns`.
    row_at: Vec<u32>,
    /// Place of each axis unknown of each body ([`NONE`] if the body is folded or the axis unused).
    body_at: Vec<[u32; 6]>,
    /// Where each column of the matrix's strict upper triangle starts in `ai`.
    ap: Vec<u32>,
    /// Row of each entry of the matrix's strict upper triangle, column by column.
    ai: Vec<u32>,
    /// Where the pattern of each row of `L` starts in `rc`.
    rp: Vec<u32>,
    /// Columns of each row of `L`, in the (topological) order the factorisation visits them.
    rc: Vec<u32>,
    /// Place of each entry of `rc` in the column store.
    rpos: Vec<u32>,
    /// Where each column of `L` starts in `li` and `lx`.
    lp: Vec<u32>,
    /// Row of each entry of `L`, column by column, ascending within a column.
    li: Vec<u32>,
    /// Ordering scratch: each node's uneliminated neighbours, ascending.
    adj: Vec<Vec<u32>>,
    /// Ordering scratch: each node's degree, in unknowns.
    degree: Vec<u32>,
    /// Ordering scratch: nodes already eliminated.
    done: Vec<bool>,
    /// Ordering scratch: nodes that may be eliminated (a row once one of its bodies is).
    ready: Vec<bool>,
    /// Ordering scratch: eligible nodes by (degree, node), with stale entries skipped.
    heap: BinaryHeap<Reverse<(u32, u32)>>,
    /// Ordering scratch: a neighbour list being merged.
    merged: Vec<u32>,
    /// Symbolic scratch: the last column (or row) that reached each unknown.
    mark: Vec<u32>,
    /// Symbolic scratch: the elimination tree.
    parent: Vec<u32>,
    /// Symbolic scratch: the path being walked up the tree.
    stack: Vec<u32>,
    /// Symbolic scratch: the pattern of the row being found, filled from the end.
    pattern: Vec<u32>,
    /// Scratch: per-body row counts, then per-column entry counts.
    count: Vec<u32>,
    /// Both sides of each row, worked out once per factorisation (see [`Side::symmetric`]).
    sides: Vec<[Side; 2]>,
    /// Power-of-two scale of each unknown, as in the envelope factor.
    t: Vec<i32>,
    /// Diagonal of the scaled matrix, `Q` fractional bits.
    adiag: Vec<i64>,
    /// Strict upper triangle of the scaled matrix (entries like `ai`), `Q` fractional bits.
    ax: Vec<i64>,
    /// Second scale of each unknown, fixed when it is eliminated: its pivot times `4^g` lies
    /// between ¼ and 1 in magnitude.
    g: Vec<i32>,
    /// Reciprocal of each pivot (after both scales), `QR` fractional bits.
    rinv: Vec<i64>,
    /// Unit-triangular factor entries (after both scales), `QL` fractional bits.
    lx: Vec<i64>,
    /// The row of `L` being computed, as a dense work vector, 62 fractional bits.
    y: Vec<i128>,
    /// The entries of the row of `L` being computed, in pattern order, before its scale.
    lrow: Vec<i128>,
}

/// `out = (a ∪ b) \ skip`, for `a` and `b` ascending without repeats; `out` is too.
fn merge_into(out: &mut Vec<u32>, a: &[u32], b: &[u32], skip: [u32; 2]) {
    out.clear();
    let (mut i, mut j) = (0, 0);
    loop {
        let v = match (a.get(i), b.get(j)) {
            (Some(&x), Some(&y)) => {
                if x <= y {
                    i += 1;
                }
                if y <= x {
                    j += 1;
                }
                x.min(y)
            }
            (Some(&x), None) => {
                i += 1;
                x
            }
            (None, Some(&y)) => {
                j += 1;
                y
            }
            (None, None) => break,
        };
        if v != skip[0] && v != skip[1] {
            out.push(v);
        }
    }
}

impl Sparse {
    /// Works out everything about the factor of the structure `key` that does not depend on
    /// numbers: the bodies, the elimination order, the pattern of the factor, its cost.
    /// Leaves `fits` false if the structure cannot be factored this way.
    fn analyse(&mut self, key: &[u32]) {
        self.fits = false;
        self.work = u64::MAX;
        let n = key.len() / KEY;
        self.n = n;
        let side = |i: usize, s: usize| {
            (
                key[i * KEY + s],
                ((key[i * KEY + 2] >> (8 * s)) & 0xff) as u8,
            )
        };
        // The bodies: every slot some side acts on a free axis of.
        self.slots.clear();
        for i in 0..n {
            for s in 0..2 {
                let (slot, mask) = side(i, s);
                if slot != 0 && mask != 0 {
                    self.slots.push(slot);
                }
            }
        }
        self.slots.sort_unstable();
        self.slots.dedup();
        let nb = self.slots.len();
        self.row_body.clear();
        self.row_mask.clear();
        self.body_mask.clear();
        self.body_mask.resize(nb, 0);
        for i in 0..n {
            let mut body = [NONE; 2];
            let mut mask = [0u8; 2];
            for s in 0..2 {
                let (slot, m) = side(i, s);
                if slot == 0 || m == 0 {
                    continue;
                }
                let Ok(b) = self.slots.binary_search(&slot) else {
                    return;
                };
                body[s] = b as u32;
                mask[s] = m;
                self.body_mask[b] |= m;
            }
            // A row acting twice on one body has no single coupling to it; leave such a
            // group to the envelope factor.
            if body[0] != NONE && body[0] == body[1] {
                return;
            }
            self.row_body.push(body);
            self.row_mask.push(mask);
        }
        // Rows of each body.
        self.count.clear();
        self.count.resize(nb, 0);
        for body in &self.row_body {
            for &b in body.iter().filter(|&&b| b != NONE) {
                self.count[b as usize] += 1;
            }
        }
        self.body_rows_at.clear();
        self.body_rows_at.push(0);
        let mut total = 0u32;
        for b in 0..nb {
            total += self.count[b];
            self.body_rows_at.push(total);
            self.count[b] = self.body_rows_at[b];
        }
        self.body_rows.clear();
        self.body_rows.resize(total as usize, 0);
        for (r, body) in self.row_body.iter().enumerate() {
            for &b in body.iter().filter(|&&b| b != NONE) {
                let at = &mut self.count[b as usize];
                self.body_rows[*at as usize] = r as u32;
                *at += 1;
            }
        }
        self.order_nodes();
        self.place_unknowns();
        if !self.symbolic() {
            return;
        }
        let m = self.unknowns.len() as u64;
        let nnz = self.li.len() as u64;
        // Each entry of column i of `L` costs an update per later entry of that column.
        let mut steps = self.ai.len() as u64 + nnz;
        for k in 0..self.unknowns.len() {
            let c = u64::from(self.lp[k + 1] - self.lp[k]);
            steps += c * c.saturating_sub(1) / 2;
        }
        self.work = SPARSE_STEP_COST * (steps + 2 * SOLVES_PER_BUILD * (nnz + m));
        self.fits = true;
    }

    /// The rows acting on body `b`.
    fn rows_of(&self, b: usize) -> &[u32] {
        &self.body_rows[self.body_rows_at[b] as usize..self.body_rows_at[b + 1] as usize]
    }

    /// The side of row `r` that acts on body `b`.
    fn side_on(&self, r: usize, b: u32) -> usize {
        usize::from(self.row_body[r][0] != b)
    }

    /// Minimum-degree order of the graph of rows (nodes `0..n`) and bodies (`n..`): a row is
    /// joined to each body it acts on, and eliminating a node joins all its neighbours. The
    /// degree of a node counts unknowns (a body has one per axis). A row becomes eligible
    /// once one of its bodies is eliminated (or at once if it acts on none); ties go to the
    /// lower node, so the order is deterministic.
    fn order_nodes(&mut self) {
        let n = self.n;
        let total = n + self.slots.len();
        if self.adj.len() < total {
            self.adj.resize_with(total, Vec::new);
        }
        for list in &mut self.adj[..total] {
            list.clear();
        }
        for r in 0..n {
            for &b in self.row_body[r].iter().filter(|&&b| b != NONE) {
                self.adj[r].push(n as u32 + b);
                self.adj[n + b as usize].push(r as u32);
            }
            self.adj[r].sort_unstable();
        }
        let size = |v: u32, mask: &[u8]| {
            if (v as usize) < n {
                1
            } else {
                mask[v as usize - n].count_ones()
            }
        };
        self.degree.clear();
        self.done.clear();
        self.done.resize(total, false);
        self.ready.clear();
        self.heap.clear();
        for v in 0..total {
            let degree: u32 = self.adj[v].iter().map(|&u| size(u, &self.body_mask)).sum();
            self.degree.push(degree);
            let ready = v >= n || self.adj[v].is_empty();
            self.ready.push(ready);
            if ready {
                self.heap.push(Reverse((degree, v as u32)));
            }
        }
        self.nodes.clear();
        while let Some(Reverse((degree, p))) = self.heap.pop() {
            let pu = p as usize;
            if self.done[pu] || degree != self.degree[pu] {
                continue;
            }
            self.done[pu] = true;
            self.nodes.push(p);
            let list = std::mem::take(&mut self.adj[pu]);
            for &u in &list {
                let uu = u as usize;
                merge_into(&mut self.merged, &self.adj[uu], &list, [u, p]);
                std::mem::swap(&mut self.adj[uu], &mut self.merged);
                if pu >= n && uu < n {
                    self.ready[uu] = true;
                }
                let degree = self.adj[uu].iter().map(|&w| size(w, &self.body_mask)).sum();
                self.degree[uu] = degree;
                if self.ready[uu] {
                    self.heap.push(Reverse((degree, u)));
                }
            }
            self.adj[pu] = list;
            self.adj[pu].clear();
        }
    }

    /// From the node order: which bodies are folded into the row block (eliminated before
    /// all their rows), and the list of unknowns in elimination order.
    fn place_unknowns(&mut self) {
        let n = self.n;
        let nb = self.slots.len();
        self.node_at.clear();
        self.node_at.resize(n + nb, NONE);
        for (at, &v) in self.nodes.iter().enumerate() {
            self.node_at[v as usize] = at as u32;
        }
        self.folded.clear();
        for b in 0..nb {
            let at = self.node_at[n + b];
            let folded = self
                .rows_of(b)
                .iter()
                .all(|&r| self.node_at[r as usize] > at);
            self.folded.push(folded);
        }
        self.unknowns.clear();
        self.row_at.clear();
        self.row_at.resize(n, NONE);
        self.body_at.clear();
        self.body_at.resize(nb, [NONE; 6]);
        for &v in &self.nodes {
            let v = v as usize;
            if v < n {
                self.row_at[v] = self.unknowns.len() as u32;
                self.unknowns.push(v as u32);
            } else if !self.folded[v - n] {
                let b = v - n;
                for c in 0..6 {
                    if self.body_mask[b] & (1 << c) != 0 {
                        self.body_at[b][c] = self.unknowns.len() as u32;
                        self.unknowns.push(BODY | ((b as u32) << 3) | c as u32);
                    }
                }
            }
        }
    }

    /// The pattern of the matrix over the unknowns, its elimination tree, and the pattern of
    /// `L` by rows (in the order the factorisation visits it) and by columns. `false` if the
    /// factor would exceed [`DIRECT_MAX_FILL`].
    fn symbolic(&mut self) -> bool {
        self.matrix_pattern();
        let m = self.unknowns.len();
        // Elimination tree and row patterns: the pattern of row k of L is every node reached
        // by walking up the tree from each entry of column k of the matrix, stopping at nodes
        // already reached. Walks are stacked so that each node comes after its descendants.
        self.mark.fill(NONE);
        self.parent.clear();
        self.parent.resize(m, NONE);
        self.count.clear();
        self.count.resize(m, 0);
        self.stack.clear();
        self.stack.resize(m, 0);
        self.pattern.clear();
        self.pattern.resize(m, 0);
        self.rp.clear();
        self.rc.clear();
        self.rpos.clear();
        self.rp.push(0);
        for k in 0..m {
            let kk = k as u32;
            self.mark[k] = kk;
            let mut top = m;
            for p in self.ap[k] as usize..self.ap[k + 1] as usize {
                let mut i = self.ai[p];
                let mut len = 0usize;
                while self.mark[i as usize] != kk {
                    if self.parent[i as usize] == NONE {
                        self.parent[i as usize] = kk;
                    }
                    self.stack[len] = i;
                    len += 1;
                    self.mark[i as usize] = kk;
                    i = self.parent[i as usize];
                }
                while len > 0 {
                    top -= 1;
                    len -= 1;
                    self.pattern[top] = self.stack[len];
                }
            }
            for &i in &self.pattern[top..m] {
                self.rc.push(i);
                self.rpos.push(self.count[i as usize]);
                self.count[i as usize] += 1;
            }
            if self.rc.len() > SPARSE_MAX_FILL {
                return false;
            }
            self.rp.push(self.rc.len() as u32);
        }
        self.lp.clear();
        let mut at = 0u32;
        for k in 0..m {
            self.lp.push(at);
            at += self.count[k];
        }
        self.lp.push(at);
        self.li.clear();
        self.li.resize(at as usize, 0);
        for k in 0..m {
            for t in self.rp[k] as usize..self.rp[k + 1] as usize {
                let i = self.rc[t] as usize;
                self.rpos[t] += self.lp[i];
                self.li[self.rpos[t] as usize] = k as u32;
            }
        }
        true
    }

    /// The strict upper triangle of the matrix pattern over the unknowns, by columns: a row
    /// couples with the axes of its unfolded bodies and with the rows it shares a folded
    /// body with (where their axes on it meet), and a body's angular axes with each other.
    fn matrix_pattern(&mut self) {
        let Self {
            unknowns,
            row_body,
            row_mask,
            body_mask,
            body_rows_at,
            body_rows,
            folded,
            row_at,
            body_at,
            ap,
            ai,
            mark,
            ..
        } = self;
        let m = unknowns.len();
        mark.clear();
        mark.resize(m, NONE);
        ap.clear();
        ai.clear();
        let rows_of = |b: u32| {
            &body_rows[body_rows_at[b as usize] as usize..body_rows_at[b as usize + 1] as usize]
        };
        let side_on = |r: u32, b: u32| usize::from(row_body[r as usize][0] != b);
        for (k, &code) in unknowns.iter().enumerate() {
            ap.push(ai.len() as u32);
            let kk = k as u32;
            let mut add = |q: u32| {
                if q < kk && mark[q as usize] != kk {
                    mark[q as usize] = kk;
                    ai.push(q);
                }
            };
            if code & BODY == 0 {
                let r = code as usize;
                for s in 0..2 {
                    let b = row_body[r][s];
                    if b == NONE {
                        continue;
                    }
                    let mask = row_mask[r][s];
                    if folded[b as usize] {
                        // Rows that share a folded body couple where their axes on it meet.
                        for &r2 in rows_of(b) {
                            if row_mask[r2 as usize][side_on(r2, b)] & mask != 0 {
                                add(row_at[r2 as usize]);
                            }
                        }
                    } else {
                        for (c, &at) in body_at[b as usize].iter().enumerate() {
                            if mask & (1 << c) != 0 {
                                add(at);
                            }
                        }
                    }
                }
            } else {
                let b = (code & !BODY) >> 3;
                let c = (code & 7) as usize;
                for &r2 in rows_of(b) {
                    if row_mask[r2 as usize][side_on(r2, b)] & (1 << c) != 0 {
                        add(row_at[r2 as usize]);
                    }
                }
                // The angular block of the inverse inertia is full.
                if c >= 3 {
                    for c2 in 3..6 {
                        if c2 != c && body_mask[b as usize] & (1 << c2) != 0 {
                            add(body_at[b as usize][c2]);
                        }
                    }
                }
            }
        }
        ap.push(ai.len() as u32);
    }

    /// The matrix entry between unknowns `ci` and `ck` (see [`Sparse::unknowns`]) in true
    /// units with 65 fractional bits: through the folded bodies two rows share, a row's
    /// coupling to one axis of a body, or (negated) the body's inverse mass or inertia.
    fn entry(&self, ci: u32, ck: u32, bodies: &[SolverBody]) -> Option<i128> {
        match (ci & BODY != 0, ck & BODY != 0) {
            (false, false) => {
                let (ri, rk) = (ci as usize, ck as usize);
                let mut sum = 0i128;
                for sk in 0..2 {
                    let b = self.row_body[rk][sk];
                    if b == NONE || !self.folded[b as usize] {
                        continue;
                    }
                    for si in 0..2 {
                        if self.row_body[ri][si] == b {
                            sum =
                                sum.checked_add(self.sides[rk][sk].couple(&self.sides[ri][si])?)?;
                        }
                    }
                }
                Some(sum)
            }
            (true, true) => {
                let b = (ck & !BODY) >> 3;
                let body = bodies.get(*self.slots.get(b as usize)? as usize)?;
                let w = w_twice(
                    body,
                    self.body_mask[b as usize],
                    (ci & 7) as usize,
                    (ck & 7) as usize,
                );
                w.checked_mul(1 << 32)?.checked_neg()
            }
            (body_first, _) => {
                let (r, axis) = if body_first { (ck, ci) } else { (ci, ck) };
                let b = (axis & !BODY) >> 3;
                let s = self.side_on(r as usize, b);
                self.sides[r as usize][s].response[(axis & 7) as usize].checked_mul(1 << 16)
            }
        }
    }

    /// Assembles the scaled matrix of the rows `set` (positions into `order`, which indexes
    /// `rows`) and factors it, unknown by unknown in elimination order.
    fn factor(
        &mut self,
        rows: &[Row],
        order: &[u32],
        set: &[u32],
        bodies: &[SolverBody],
    ) -> Option<()> {
        let n = self.n;
        let m = self.unknowns.len();
        if set.len() != n || n == 0 {
            return None;
        }
        let row = |i: usize| rows.get(*order.get(*set.get(i)? as usize)? as usize);
        self.sides.clear();
        for i in 0..n {
            let r = row(i)?;
            let mask = |s: usize| {
                let b = self.row_body[i][s];
                if b == NONE {
                    0
                } else {
                    self.body_mask[b as usize]
                }
            };
            let a = Side::symmetric(r.a, -r.lin, r.ang_a, bodies.get(r.a as usize)?, mask(0))?;
            let b = Side::symmetric(r.b, r.lin, r.ang_b, bodies.get(r.b as usize)?, mask(1))?;
            self.sides.push([a, b]);
        }
        // Scales from the full diagonal (a row's includes the bodies that stay unknowns),
        // and the diagonal of the matrix itself (a row's includes only the folded bodies).
        self.t.clear();
        self.adiag.clear();
        for k in 0..m {
            let code = self.unknowns[k];
            let (full, diagonal) = if code & BODY == 0 {
                let r = code as usize;
                let gamma = i128::from(row(r)?.gamma.0).checked_mul(1 << 33)?;
                let (mut full, mut diagonal) = (gamma, gamma);
                for s in 0..2 {
                    let side = &self.sides[r][s];
                    let own = side.couple(side)?;
                    full = full.checked_add(own)?;
                    let b = self.row_body[r][s];
                    if b != NONE && self.folded[b as usize] {
                        diagonal = diagonal.checked_add(own)?;
                    }
                }
                (full, diagonal)
            } else {
                let w = -self.entry(code, code, bodies)?;
                (w, -w)
            };
            if full <= 0 {
                return None;
            }
            let t = scale_exponent(full, 1);
            self.t.push(t);
            self.adiag
                .push(i64::try_from(shift(diagonal, -(2 * t + 1))?).ok()?);
        }
        self.ax.clear();
        for k in 0..m {
            for p in self.ap[k] as usize..self.ap[k + 1] as usize {
                let i = self.ai[p] as usize;
                let v = self.entry(self.unknowns[i], self.unknowns[k], bodies)?;
                self.ax
                    .push(i64::try_from(shift(v, -(self.t[i] + self.t[k] + 1))?).ok()?);
            }
        }
        self.eliminate()
    }

    /// The numeric factorisation, row by row of `L` (up-looking): row `k` solves the
    /// triangle of the rows before it against column `k` of the matrix, then picks the
    /// second scale of unknown `k` from its pivot.
    ///
    /// Row `k` is computed with the earlier unknowns at their final scale and unknown `k`
    /// at its first scale only; scaling unknown `k` afterwards multiplies row `k` of the
    /// unit-triangular factor by `2^g` and the pivot by `4^g`, and touches nothing else.
    fn eliminate(&mut self) -> Option<()> {
        let m = self.unknowns.len();
        self.g.clear();
        self.rinv.clear();
        self.lx.clear();
        self.lx.resize(self.li.len(), 0);
        self.y.clear();
        self.y.resize(m, 0);
        // As in the envelope factor; the pivot of a row unknown is at least its compliance
        // in exact arithmetic (its Schur complement is that of `Γ` plus something positive
        // semi-definite), and that of a body unknown at most minus the smallest pivot of its
        // own inverse mass and inertia.
        let floor = 1i128 << (Q - PIVOT_FLOOR_BITS);
        for k in 0..m {
            let mut d = i128::from(self.adiag[k]);
            for p in self.ap[k] as usize..self.ap[k + 1] as usize {
                let i = self.ai[p] as usize;
                self.y[i] = shift(i128::from(self.ax[p]), self.g[i])?;
            }
            self.lrow.clear();
            for t in self.rp[k] as usize..self.rp[k + 1] as usize {
                let i = self.rc[t] as usize;
                let yi = std::mem::take(&mut self.y[i]);
                let above = self.lp[i] as usize..self.rpos[t] as usize;
                if yi != 0 {
                    if let Ok(y64) = i64::try_from(yi) {
                        let y64 = i128::from(y64);
                        for p in above {
                            let j = self.li[p] as usize;
                            let step = (i128::from(self.lx[p]) * y64) >> QL;
                            self.y[j] = self.y[j].checked_sub(step)?;
                        }
                    } else {
                        for p in above {
                            let j = self.li[p] as usize;
                            let step = mul_shr(i128::from(self.lx[p]), yi, QL)?;
                            self.y[j] = self.y[j].checked_sub(step)?;
                        }
                    }
                }
                // l = y / pivot, with `QL` fractional bits.
                let l = mul_shr(yi, i128::from(self.rinv[i]), Q)? >> (QR - QL);
                d = d.checked_sub(mul_shr(l, yi, QL)?)?;
                self.lrow.push(l);
            }
            if self.unknowns[k] & BODY != 0 {
                d = d.min(-floor);
            } else {
                d = d.max(floor);
            }
            // Bring the pivot between ¼ and 1 in magnitude.
            let g = -scale_exponent(d, 0);
            let pivot = shift(d, 2 * g)?;
            self.g.push(g);
            self.rinv
                .push(i64::try_from((1i128 << (Q + QR)) / pivot).ok()?);
            for (t, &l) in (self.rp[k] as usize..self.rp[k + 1] as usize).zip(&self.lrow) {
                self.lx[self.rpos[t] as usize] = i64::try_from(shift(l, g)?).ok()?;
            }
        }
        Some(())
    }

    /// Forward substitution, pivots and backward substitution through the factor (see
    /// [`DirectFactor::solve`]); rows are in `set` order and `x` is scratch.
    fn solve(
        &self,
        rows: &[Row],
        order: &[u32],
        set: &[u32],
        residual: &[Fixed],
        out: &mut [Fixed],
        x: &mut Vec<i128>,
    ) -> Option<()> {
        let m = self.unknowns.len();
        if self.g.len() != m || set.len() != self.n {
            return None;
        }
        x.clear();
        x.resize(m, 0);
        for (k, &code) in self.unknowns.iter().enumerate() {
            if code & BODY == 0 {
                let r = i128::from(residual.get(code as usize)?.to_bits());
                x[k] = shift(r, QI - 16 + SCALE - self.t[k] + self.g[k])?;
            }
        }
        // Forward: L z = b, column by column.
        for k in 0..m {
            let zk = x[k];
            if zk == 0 {
                continue;
            }
            for p in self.lp[k] as usize..self.lp[k + 1] as usize {
                let j = self.li[p] as usize;
                x[j] = x[j].checked_sub(mul_shr(i128::from(self.lx[p]), zk, QL)?)?;
            }
        }
        // Pivots and backward: Lᵀ x = D⁻¹ z, row by row of Lᵀ.
        for k in (0..m).rev() {
            let mut v = mul_shr(x[k], i128::from(self.rinv[k]), QR)?;
            for p in self.lp[k] as usize..self.lp[k + 1] as usize {
                let j = self.li[p] as usize;
                v = v.checked_sub(mul_shr(i128::from(self.lx[p]), x[j], QL)?)?;
            }
            x[k] = v;
        }
        for (k, &code) in self.unknowns.iter().enumerate() {
            if code & BODY == 0 {
                let i = code as usize;
                let r = rows.get(*order.get(*set.get(i)? as usize)? as usize)?;
                // Impulse in N·s with 32 fractional bits, then in the row's unit.
                let fine = shift(x[k], self.g[k] + SCALE - self.t[k] - (QI - 32))?;
                let unit = shift(fine, i32::from(r.shift) - 16)?;
                *out.get_mut(i)? = Fixed::from_bits(i64::try_from(unit).ok()?);
            }
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::{DirectFactor, Envelope, KEY, Method, Q, isqrt, mul_shr, shift};
    use crate::math::{Hi, HiMat3, HiVec3};
    use crate::row::{Row, SolverBody};
    use renew_fixed::{Fixed, Vec3};

    #[test]
    fn shifts_and_divisions_that_would_overflow_report_it() {
        assert_eq!(shift(3, 4), Some(48));
        assert_eq!(shift(-48, -4), Some(-3));
        assert_eq!(shift(-1, -4), Some(-1), "rounds toward negative infinity");
        assert_eq!(shift(1 << 100, 40), None, "past 127 bits");
        assert_eq!(shift(1, 127), None);
        assert_eq!(shift(0, 126), Some(0));
        // A division by a pivot is a multiplication by its reciprocal `2^(2Q) / pivot`.
        let half = 1i128 << (Q - 1);
        assert_eq!(
            mul_shr(half * 3, (1i128 << (2 * Q)) / half, Q),
            Some(half * 6),
            "1.5 / 0.5 = 3"
        );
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

    #[test]
    fn wide_products_floor_and_report_overflow() {
        // Products that fit an i128 though a factor does not fit an i64 take the slow path;
        // the reference is the exact product, floored.
        for (a, b, s) in [
            (3i128, 5i128, 1u32),
            (-3, 5, 1),
            (1 << 80, 1 << 40, 62),
            (-(1 << 80) - 7, (1 << 40) + 3, 48),
            ((1 << 90) + 12345, -(1 << 20) - 1, 60),
            (-(1 << 70) + 1, -(1 << 50) - 9, 30),
        ] {
            assert_eq!(mul_shr(a, b, s), Some((a * b) >> s), "{a} {b} {s}");
        }
        assert_eq!(
            mul_shr(-1, 1, 10),
            Some(-1),
            "rounds toward negative infinity"
        );
        assert_eq!(mul_shr(i128::MAX, i128::MAX, 10), None);
    }

    /// A small deterministic generator for test inputs.
    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            self.0 >> 33
        }
        /// A value in `-range..=range` thousandths.
        fn milli(&mut self, range: i32) -> Fixed {
            let span = (2 * range + 1) as u64;
            Fixed::from_ratio((self.next() % span) as i32 - range, 1000)
        }
        fn vec(&mut self, range: i32) -> Vec3 {
            Vec3::new(self.milli(range), self.milli(range), self.milli(range))
        }
    }

    /// A body with inverse mass `1 / mass` and a world inverse inertia `R diag R^T`-like
    /// symmetric positive-definite matrix built from `inertia` and a mixing term.
    fn body(mass_milli: i64, inertia: [i64; 3], mix: i64) -> SolverBody {
        let inv = |v: i64| (1i64 << 32) * 1000 / v;
        let mut b = SolverBody::FIXED;
        let m = Hi(inv(mass_milli));
        b.inv_mass = HiVec3 { x: m, y: m, z: m };
        let mut i = HiMat3::diagonal(
            Hi(inv(inertia[0])),
            Hi(inv(inertia[1])),
            Hi(inv(inertia[2])),
        );
        // Off-diagonal coupling well inside diagonal dominance.
        let off = i.m[0][0].min(i.m[1][1]).min(i.m[2][2]) / 4 * mix / 4;
        i.m[0][1] = off;
        i.m[1][0] = off;
        i.m[1][2] = -off / 2;
        i.m[2][1] = -off / 2;
        b.inv_inertia = i;
        b
    }

    /// A row between `a` and `b` with a random direction and lever arms; a lock-like
    /// compliance of `K / 2^soft` (or a fixed spring compliance when `spring` is set).
    fn row(rng: &mut Lcg, bodies: &[SolverBody], a: u32, b: u32, soft: u32) -> Row {
        let mut r = Row::EMPTY;
        r.a = a;
        r.b = b;
        r.lin = rng.vec(1000);
        r.ang_a = rng.vec(400);
        r.ang_b = rng.vec(400);
        r.shift = 16;
        let k = super::row_sides(&r, bodies)
            .and_then(|s| super::coupling(&s, &s))
            .unwrap_or(0);
        // K in Q64; the compliance is Q32.
        r.gamma = Hi(i64::try_from((k >> 32 >> soft).max(1)).unwrap_or(i64::MAX));
        r
    }

    /// `(J W Jᵀ + Γ) x - r` per row, in m/s with 32 fractional bits, with `x` the solved
    /// impulses (rows carry `shift` 16, so `out` has 32 fractional bits of N·s).
    fn residual_of(rows: &[Row], bodies: &[SolverBody], x: &[Fixed], r: &[Fixed]) -> Vec<i128> {
        let sides: Vec<_> = rows
            .iter()
            .map(|row| super::row_sides(row, bodies).expect("sides"))
            .collect();
        (0..rows.len())
            .map(|i| {
                // Q64 × Q32 = Q96, back to Q32.
                let mut sum = 0i128;
                for j in 0..rows.len() {
                    let g = super::coupling(&sides[i], &sides[j]).expect("coupling");
                    sum += ((g >> 32) * i128::from(x[j].to_bits())) >> 32;
                }
                sum += (i128::from(rows[i].gamma.0) * i128::from(x[i].to_bits())) >> 32;
                sum - (i128::from(r[i].to_bits()) << 16)
            })
            .collect()
    }

    /// Builds the factor of all `rows` with `method`, solves for `r` and returns the
    /// impulses in `set` order.
    fn solve_with(
        rows: &[Row],
        bodies: &[SolverBody],
        r: &[Fixed],
        method: Method,
    ) -> Option<Vec<Fixed>> {
        let order: Vec<u32> = (0..rows.len() as u32).collect();
        let mut f = DirectFactor {
            set: order.clone(),
            ..DirectFactor::default()
        };
        f.build_with(rows, &order, bodies, Some(method));
        if !f.ok || f.method != method {
            return None;
        }
        let residual: Vec<Fixed> = f.idx.iter().map(|&i| r[i as usize]).collect();
        let mut out = vec![Fixed::ZERO; rows.len()];
        f.solve(rows, &order, &residual, &mut out)?;
        let mut by_row = vec![Fixed::ZERO; rows.len()];
        for (i, &k) in f.idx.iter().enumerate() {
            by_row[k as usize] = out[i];
        }
        Some(by_row)
    }

    /// Solves `rows` both ways and checks the sparse solution against the envelope one and
    /// against the system itself.
    fn check(rows: &[Row], bodies: &[SolverBody], rng: &mut Lcg) {
        let r: Vec<Fixed> = (0..rows.len()).map(|_| rng.milli(3000)).collect();
        let dense = solve_with(rows, bodies, &r, Method::Envelope).expect("envelope factor");
        let sparse = solve_with(rows, bodies, &r, Method::Sparse).expect("sparse factor");
        let scale = dense
            .iter()
            .map(|v| v.to_bits().unsigned_abs())
            .max()
            .unwrap_or(0);
        for (i, (d, s)) in dense.iter().zip(&sparse).enumerate() {
            let diff = (d.to_bits() - s.to_bits()).unsigned_abs();
            assert!(
                diff <= 64 + (scale >> 24),
                "row {i}: envelope {d:?} sparse {s:?} (largest {scale})"
            );
        }
        // Each row's equation holds to within the rounding of the impulses (2^-32 N·s
        // times the row's couplings) plus a margin.
        let res = residual_of(rows, bodies, &sparse, &r);
        let sides: Vec<_> = rows
            .iter()
            .map(|row| super::row_sides(row, bodies).expect("sides"))
            .collect();
        for (i, e) in res.iter().enumerate() {
            let mut couplings = i128::from(rows[i].gamma.0);
            for j in 0..rows.len() {
                couplings += super::coupling(&sides[i], &sides[j]).expect("c").abs() >> 32;
            }
            // Q32 velocity error against Q32 couplings times a few units of the last place.
            let bound = (couplings >> 28) + (1 << 12);
            assert!(e.abs() <= bound, "row {i}: residual {e} beyond {bound}");
        }
    }

    fn bodies(rng: &mut Lcg, count: usize) -> Vec<SolverBody> {
        let mut out = vec![SolverBody::FIXED];
        for i in 0..count {
            let mass = 200 + (rng.next() % 40_000) as i64;
            let inertia = [
                20 + (rng.next() % 4000) as i64,
                20 + (rng.next() % 4000) as i64,
                20 + (rng.next() % 4000) as i64,
            ];
            out.push(body(mass, inertia, (i % 3) as i64));
        }
        out
    }

    #[test]
    fn sparse_matches_envelope_on_small_groups() {
        let mut rng = Lcg(7);
        let mut bs = bodies(&mut rng, 4);
        // Body 3 cannot move along y nor turn about x.
        bs[3].inv_mass.y = Hi::ZERO;
        for k in 0..3 {
            bs[3].inv_inertia.m[0][k] = 0;
            bs[3].inv_inertia.m[k][0] = 0;
        }
        let rows = vec![
            row(&mut rng, &bs, 0, 1, 12),
            row(&mut rng, &bs, 0, 1, 12),
            row(&mut rng, &bs, 1, 2, 8),
            row(&mut rng, &bs, 2, 3, 12),
            row(&mut rng, &bs, 3, 0, 10),
            row(&mut rng, &bs, 1, 3, 12),
            row(&mut rng, &bs, 4, 2, 6),
        ];
        check(&rows, &bs, &mut rng);
        // A row on one body only, against the immovable one.
        check(&rows[4..5], &bs, &mut rng);
    }

    #[test]
    fn sparse_matches_envelope_on_redundant_rows() {
        let mut rng = Lcg(11);
        let bs = bodies(&mut rng, 2);
        let mut rows = vec![row(&mut rng, &bs, 1, 2, 12), row(&mut rng, &bs, 0, 1, 12)];
        // The same constraint twice: only the compliance keeps the system regular.
        let mut twin = rows[0];
        twin.gamma = Hi(twin.gamma.0 + 1);
        rows.push(twin);
        check(&rows, &bs, &mut rng);
    }

    #[test]
    fn sparse_matches_envelope_on_a_hub_and_on_a_chain() {
        let mut rng = Lcg(3);
        let n = 24;
        let mut bs = bodies(&mut rng, n + 1);
        // A heavy hub (body 1) on the immovable body, with light children.
        bs[1] = body(20_000, [2000, 2500, 3000], 1);
        let mut rows = Vec::new();
        for _ in 0..3 {
            rows.push(row(&mut rng, &bs, 0, 1, 12));
        }
        for c in 0..n as u32 {
            for _ in 0..3 {
                rows.push(row(&mut rng, &bs, 1, c + 2, 12));
            }
        }
        check(&rows, &bs, &mut rng);
        // The same bodies as a chain, with a few drive-like springs.
        let mut chain = Vec::new();
        for c in 0..n as u32 {
            for k in 0..4 {
                chain.push(row(&mut rng, &bs, c, c + 1, if k == 3 { 2 } else { 12 }));
            }
        }
        check(&chain, &bs, &mut rng);
    }

    #[test]
    fn sparse_holds_up_on_a_heavy_leaf_and_a_closed_loop() {
        let mut rng = Lcg(5);
        let mut bs = bodies(&mut rng, 6);
        // A very heavy leaf hanging off a light body: the row is eliminated after the heavy
        // body, and the light one's pivot grows.
        bs[2] = body(500_000, [90_000, 80_000, 70_000], 2);
        bs[1] = body(100, [10, 12, 9], 0);
        let mut rows = Vec::new();
        for (a, b) in [(0, 1), (1, 2), (1, 3), (3, 4), (4, 5), (5, 6), (6, 3)] {
            for _ in 0..3 {
                rows.push(row(&mut rng, &bs, a, b, 12));
            }
        }
        check(&rows, &bs, &mut rng);
    }

    #[test]
    fn envelope_starts_at_the_first_earlier_row_sharing_a_body() {
        let mut rng = Lcg(13);
        for _ in 0..20 {
            // Random rows between 12 bodies (0 the immovable one), as a structural key.
            let n = 5 + (rng.next() % 40) as usize;
            let mut key = Vec::new();
            for _ in 0..n {
                key.extend_from_slice(&[(rng.next() % 12) as u32, (rng.next() % 12) as u32, 0]);
            }
            let mut env = Envelope::default();
            env.analyse(&key);
            let body_of = |i: u32| [key[i as usize * KEY], key[i as usize * KEY + 1]];
            for i in 0..n {
                let bi = body_of(env.perm[i]);
                let expected = (0..i)
                    .find(|&j| {
                        let bj = body_of(env.perm[j]);
                        bi.iter().any(|&s| s != 0 && (s == bj[0] || s == bj[1]))
                    })
                    .unwrap_or(i);
                assert_eq!(env.first[i], expected, "row {i} of {n}");
            }
        }
    }

    #[test]
    fn hubs_choose_the_sparse_factor_and_chains_the_envelope() {
        let mut rng = Lcg(9);
        let bs = bodies(&mut rng, 41);
        let mut hub = Vec::new();
        for c in 0..40u32 {
            for _ in 0..3 {
                hub.push(row(&mut rng, &bs, 1, c + 2, 12));
            }
        }
        let order: Vec<u32> = (0..hub.len() as u32).collect();
        let mut f = DirectFactor {
            set: order.clone(),
            ..DirectFactor::default()
        };
        f.build(&hub, &order, &bs);
        assert!(f.ok);
        assert_eq!(f.method, Method::Sparse);
        let mut chain = Vec::new();
        for c in 0..40u32 {
            for _ in 0..3 {
                chain.push(row(&mut rng, &bs, c, c + 1, 12));
            }
        }
        let mut f = DirectFactor {
            set: order.clone(),
            ..DirectFactor::default()
        };
        f.build(&chain, &order, &bs);
        assert!(f.ok);
        assert_eq!(f.method, Method::Envelope);
        // A rebuild with the same structure reuses the analysis and gives the same factor.
        let before = (f.idx.clone(), f.envelope.l.clone());
        f.build(&chain, &order, &bs);
        assert_eq!((f.idx.clone(), f.envelope.l.clone()), before);
    }

    #[test]
    fn nonpositive_pivots_have_no_reciprocal() {
        assert_eq!(super::reciprocal(0), None);
        assert_eq!(super::reciprocal(-1), None);
        assert_eq!(super::reciprocal(1), Some((1 << 62, 0)));
    }

    #[test]
    fn a_stale_order_or_body_cannot_reuse_a_successful_factor() {
        let mut rng = Lcg(22);
        let bs = bodies(&mut rng, 2);
        let rows = [row(&mut rng, &bs, 1, 2, 8)];
        let mut factor = DirectFactor {
            set: vec![0],
            ..DirectFactor::default()
        };
        factor.build(&rows, &[0], &bs);
        assert!(factor.ok);
        factor.build(&rows, &[1], &bs);
        assert!(!factor.ok, "the only row is gone");
        factor.build(&rows, &[0], &bs[..2]);
        assert!(!factor.ok, "the row references a removed body");
        assert!(solve_with(&rows, &bs[..2], &[Fixed::ZERO], Method::Sparse).is_none());
        factor.build(&rows, &[0], &bs);
        assert!(factor.ok, "restoring the body restores the solve");
    }

    #[test]
    fn both_factorisations_refuse_a_different_row_count_before_writing_answers() {
        let mut rng = Lcg(11);
        let bs = bodies(&mut rng, 1);
        let rows = [row(&mut rng, &bs, 0, 1, 8)];
        let key = [0, 1, 63 << 8];
        let mut profile = Envelope::default();
        profile.analyse(&key);
        let mut sparse = super::Sparse::default();
        sparse.analyse(&key);
        assert!(profile.factor(&rows, &[0], &[], &bs).is_none());
        assert!(sparse.factor(&rows, &[0], &[], &bs).is_none());
        assert!(profile.factor(&rows, &[0], &[0], &bs).is_some());
        assert!(sparse.factor(&rows, &[0], &[0], &bs).is_some());
        let delta = Fixed::from_bits(12345);
        let mut answers = [delta];
        let mut scratch = vec![13];
        assert!(
            profile
                .solve(&rows, &[0], &[], &[delta], &mut answers, &mut scratch)
                .is_none()
        );
        assert!(
            sparse
                .solve(&rows, &[0], &[], &[delta], &mut answers, &mut scratch)
                .is_none()
        );
        assert_eq!(answers, [delta]);
        assert_eq!(scratch, [13]);
    }

    #[test]
    fn a_hub_too_large_for_the_envelope_still_fits_in_body_space() {
        // At 512 rows the dense lower triangle has 131,328 entries.
        let mut rng = Lcg(15);
        let bs = bodies(&mut rng, 513);
        let rows: Vec<_> = (2..=513)
            .map(|child| row(&mut rng, &bs, 1, child, 8))
            .collect();
        let zero = vec![Fixed::ZERO; rows.len()];
        assert!(solve_with(&rows, &bs, &zero, Method::Envelope).is_none());
        assert_eq!(solve_with(&rows, &bs, &zero, Method::Sparse), Some(zero));
    }

    #[test]
    fn the_sparse_pattern_keeps_independent_axes_out_of_each_others_columns() {
        let mut sparse = super::Sparse::default();
        // Two application points on the same body must be combined
        // before factorisation. The pattern refuses a self-edge.
        sparse.analyse(&[1, 1, 1 | (1 << 8)]);
        assert!(!sparse.fits);
        // Only X and Y can move. Folding this body must couple the X
        // rows but leave the independent Y row alone.
        sparse.analyse(&[1, 0, 1, 1, 0, 2, 1, 0, 1]);
        assert!(sparse.fits);
        assert_eq!(sparse.folded, [true]);
        assert_eq!(sparse.ai.len(), 1);
        // A star with light leaves eliminates some rows before the hub
        // and retains its two free axes. Each row touches one axis.
        let mut key = Vec::new();
        for leaf in 2..12 {
            key.extend_from_slice(&[1, leaf, (1 << (leaf % 2)) | (1 << 8)]);
        }
        sparse.analyse(&key);
        assert!(sparse.fits);
        assert!(!sparse.folded[0]);
        assert_eq!(sparse.unknowns.len(), 12);
        assert_eq!(sparse.ai.len(), 10);
    }

    #[test]
    fn sparse_fill_limit_stops_analysis_and_allows_a_smaller_retry() {
        // Each separate body has 16 rows to the fixed world. Eliminating
        // it adds an independent dense 16-by-16 lower triangle: 120
        // off-diagonal entries. This reaches the real cap without a
        // cubic ordering walk over a single enormous clique.
        let groups = super::SPARSE_MAX_FILL / 120 + 1;
        let mut key = Vec::with_capacity(groups * 16 * KEY);
        for slot in 1..=u32::try_from(groups).unwrap() {
            for _ in 0..16 {
                key.extend_from_slice(&[slot, 0, 1]);
            }
        }
        let mut sparse = super::Sparse::default();
        sparse.analyse(&key);
        assert!(!sparse.fits);
        assert!(sparse.rc.len() > super::SPARSE_MAX_FILL);
        assert_eq!(sparse.work, u64::MAX);
        sparse.analyse(&key[..16 * KEY]);
        assert!(sparse.fits);
        assert_eq!(sparse.li.len(), 120);
    }
}
