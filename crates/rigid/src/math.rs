//! Arithmetic the solver needs beyond `renew_fixed`: a Q31.32 format for
//! inverse masses and inertias, a precise normalise, and the digest hasher.
//!
//! Inverse masses and inverse inertias are small numbers for heavy bodies
//! (a one-tonne body has an inverse mass of 0.001, which is 65 steps of a
//! Q47.16 value). Holding them with 32 fractional bits keeps the mass of
//! heavy bodies, and the effective mass of constraints between them, exact
//! to a few parts per million. Velocities, positions and impulses stay in
//! `Fixed`.

use renew_fixed::{Fixed, Mat3, Quat, Vec3};

/// Widens a `Fixed` to its raw pattern as an `i128`.
#[inline]
pub(crate) fn bits(f: Fixed) -> i128 {
    i128::from(f.to_bits())
}

/// Saturating narrow of an `i128` to an `i64`.
#[inline]
pub(crate) fn sat(v: i128) -> i64 {
    if v > i128::from(i64::MAX) {
        i64::MAX
    } else if v < i128::from(i64::MIN) {
        i64::MIN
    } else {
        v as i64
    }
}

/// Shifts right rounding to nearest (ties away from zero), saturating.
#[inline]
pub(crate) fn shr_round(v: i128, shift: u32) -> i64 {
    let half = 1i128 << (shift - 1);
    if v >= 0 {
        sat((v + half) >> shift)
    } else {
        sat(-((-v + half) >> shift))
    }
}

/// `a / b`, or zero when `b` is zero.
#[inline]
pub(crate) fn div(a: Fixed, b: Fixed) -> Fixed {
    if b == Fixed::ZERO { Fixed::ZERO } else { a / b }
}

/// The unit vector along `v` and the length of `v`.
///
/// The components are pre-scaled so the largest sits near bit 30 before the
/// root is taken, which keeps all sixteen fractional bits of the direction
/// even when `v` is a fraction of a millimetre long, and stays inside 64-bit
/// arithmetic. `None` for the zero vector.
pub(crate) fn normalize(v: Vec3) -> Option<(Vec3, Fixed)> {
    let (x, y, z) = (v.x.to_bits(), v.y.to_bits(), v.z.to_bits());
    let m = x.unsigned_abs().max(y.unsigned_abs()).max(z.unsigned_abs());
    if m == 0 {
        return None;
    }
    let shift = m.leading_zeros() as i32 - 33;
    let scale = |c: i64| if shift >= 0 { c << shift } else { c >> -shift };
    let (sx, sy, sz) = (scale(x), scale(y), scale(z));
    let sq = (sx * sx) as u64 + (sy * sy) as u64 + (sz * sz) as u64;
    let len = sq.isqrt() as i64;
    if len == 0 {
        return None;
    }
    let unit = |c: i64| {
        let n = c << 16;
        let q = if n >= 0 {
            (n + len / 2) / len
        } else {
            -((-n + len / 2) / len)
        };
        Fixed::from_bits(q)
    };
    let length = if shift >= 0 {
        (len + ((1i64 << shift) >> 1)) >> shift
    } else {
        len << -shift
    };
    Some((
        Vec3::new(unit(sx), unit(sy), unit(sz)),
        Fixed::from_bits(length),
    ))
}

/// The unit vector along `v`, or `fallback` for the zero vector.
#[inline]
pub(crate) fn unit_or(v: Vec3, fallback: Vec3) -> Vec3 {
    normalize(v).map_or(fallback, |(u, _)| u)
}

/// The length of `v`.
#[inline]
pub(crate) fn length(v: Vec3) -> Fixed {
    normalize(v).map_or(Fixed::ZERO, |(_, l)| l)
}

/// Two unit vectors that complete `n` (unit) to a right-handed orthonormal basis.
///
/// A pure function of `n`, so a resting contact keeps the same friction
/// directions from one step to the next.
pub(crate) fn tangents(n: Vec3) -> (Vec3, Vec3) {
    let (ax, ay, az) = (n.x.abs(), n.y.abs(), n.z.abs());
    let pick = if ax <= ay && ax <= az {
        Vec3::new(Fixed::ONE, Fixed::ZERO, Fixed::ZERO)
    } else if ay <= az {
        Vec3::new(Fixed::ZERO, Fixed::ONE, Fixed::ZERO)
    } else {
        Vec3::new(Fixed::ZERO, Fixed::ZERO, Fixed::ONE)
    };
    let t1 = unit_or(
        pick.cross(n),
        Vec3::new(Fixed::ONE, Fixed::ZERO, Fixed::ZERO),
    );
    let t2 = n.cross(t1);
    (t1, t2)
}

/// Element `(row, col)` of a column-major `Mat3`.
#[inline]
pub(crate) fn mat_el(m: &Mat3, row: usize, col: usize) -> Fixed {
    let c = m.cols[col];
    match row {
        0 => c.x,
        1 => c.y,
        _ => c.z,
    }
}

/// A Q31.32 scalar: inverse masses and constraint denominators.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Hi(pub i64);

impl Hi {
    pub(crate) const ZERO: Self = Self(0);

    /// `1 / v`, or zero when `v` is not positive.
    pub(crate) fn recip_of(v: Fixed) -> Self {
        if v <= Fixed::ZERO {
            return Self::ZERO;
        }
        Self(sat((1i128 << 48) / bits(v)))
    }

    /// From a `Fixed`.
    pub(crate) fn from_fixed(v: Fixed) -> Self {
        Self(sat(bits(v) << 16))
    }

    /// Rounded to a `Fixed`.
    pub(crate) fn to_fixed(self) -> Fixed {
        Fixed::from_bits(shr_round(i128::from(self.0), 16))
    }

    /// `self * f` as a `Fixed`.
    #[inline]
    pub(crate) fn mul(self, f: Fixed) -> Fixed {
        Fixed::from_bits(shr_round(i128::from(self.0) * bits(f), 32))
    }

    /// `self * f`, keeping 32 fractional bits.
    #[inline]
    pub(crate) fn mul_hi(self, f: Fixed) -> Self {
        Self(shr_round(i128::from(self.0) * bits(f), 16))
    }

    /// Saturating sum.
    #[inline]
    pub(crate) fn add(self, o: Self) -> Self {
        Self(self.0.saturating_add(o.0))
    }
}

/// A vector of Q31.32 components: an inverse mass or inverse inertia
/// already applied to a constraint direction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct HiVec3 {
    pub x: Hi,
    pub y: Hi,
    pub z: Hi,
}

impl HiVec3 {
    pub(crate) const ZERO: Self = Self {
        x: Hi::ZERO,
        y: Hi::ZERO,
        z: Hi::ZERO,
    };

    /// `self * s` as a `Fixed` vector: the velocity change an impulse `s` causes.
    #[inline]
    pub(crate) fn scale(self, s: Fixed) -> Vec3 {
        Vec3::new(self.x.mul(s), self.y.mul(s), self.z.mul(s))
    }

    /// `self · v`, keeping 32 fractional bits.
    #[inline]
    pub(crate) fn dot(self, v: Vec3) -> Hi {
        let sum = i128::from(self.x.0) * bits(v.x)
            + i128::from(self.y.0) * bits(v.y)
            + i128::from(self.z.0) * bits(v.z);
        Hi(shr_round(sum, 16))
    }

    /// Every component divided by `2^shift`.
    #[inline]
    pub(crate) fn shifted_down(self, shift: u32) -> Self {
        Self {
            x: Hi(self.x.0 >> shift),
            y: Hi(self.y.0 >> shift),
            z: Hi(self.z.0 >> shift),
        }
    }

    /// Component-wise product with a `Fixed` vector, keeping 32 fractional bits.
    #[inline]
    pub(crate) fn mul_components(self, v: Vec3) -> Self {
        Self {
            x: self.x.mul_hi(v.x),
            y: self.y.mul_hi(v.y),
            z: self.z.mul_hi(v.z),
        }
    }

    /// Component-wise product with a `Fixed` vector, as `Fixed`.
    #[inline]
    pub(crate) fn mul_vec(self, v: Vec3) -> Vec3 {
        Vec3::new(self.x.mul(v.x), self.y.mul(v.y), self.z.mul(v.z))
    }
}

/// A 3×3 matrix of Q31.32 entries, `m[row][col]`: an inertia tensor or its inverse.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct HiMat3 {
    pub m: [[i64; 3]; 3],
}

impl HiMat3 {
    pub(crate) const ZERO: Self = Self { m: [[0; 3]; 3] };

    /// A diagonal matrix.
    pub(crate) fn diagonal(x: Hi, y: Hi, z: Hi) -> Self {
        let mut out = Self::ZERO;
        out.m[0][0] = x.0;
        out.m[1][1] = y.0;
        out.m[2][2] = z.0;
        out
    }

    /// `self * v`, keeping 32 fractional bits.
    #[inline]
    pub(crate) fn mul_vec(&self, v: Vec3) -> HiVec3 {
        let (x, y, z) = (bits(v.x), bits(v.y), bits(v.z));
        let row = |r: &[i64; 3]| {
            Hi(shr_round(
                i128::from(r[0]) * x + i128::from(r[1]) * y + i128::from(r[2]) * z,
                16,
            ))
        };
        HiVec3 {
            x: row(&self.m[0]),
            y: row(&self.m[1]),
            z: row(&self.m[2]),
        }
    }

    /// `R * self * Rᵀ` for a rotation matrix `R`.
    pub(crate) fn rotated(&self, r: &Mat3) -> Self {
        let mut t = [[0i64; 3]; 3];
        for (i, t_row) in t.iter_mut().enumerate() {
            for (j, t_el) in t_row.iter_mut().enumerate() {
                let mut sum = 0i128;
                for k in 0..3 {
                    sum += bits(mat_el(r, i, k)) * i128::from(self.m[k][j]);
                }
                *t_el = shr_round(sum, 16);
            }
        }
        let mut out = Self::ZERO;
        for i in 0..3 {
            for j in 0..3 {
                let mut sum = 0i128;
                for (k, t_el) in t[i].iter().enumerate() {
                    sum += i128::from(*t_el) * bits(mat_el(r, j, k));
                }
                out.m[i][j] = shr_round(sum, 16);
            }
        }
        out
    }

    /// Element-wise sum.
    pub(crate) fn add(&self, o: &Self) -> Self {
        let mut out = *self;
        for i in 0..3 {
            for j in 0..3 {
                out.m[i][j] = out.m[i][j].saturating_add(o.m[i][j]);
            }
        }
        out
    }

    /// Every entry multiplied by `s`.
    pub(crate) fn scaled(&self, s: Fixed) -> Self {
        let mut out = *self;
        for row in &mut out.m {
            for el in row {
                *el = shr_round(i128::from(*el) * bits(s), 16);
            }
        }
        out
    }

    /// Rounded to a `Fixed` matrix.
    pub(crate) fn to_mat3(self) -> Mat3 {
        let col = |c: usize| {
            Vec3::new(
                Hi(self.m[0][c]).to_fixed(),
                Hi(self.m[1][c]).to_fixed(),
                Hi(self.m[2][c]).to_fixed(),
            )
        };
        Mat3::from_cols(col(0), col(1), col(2))
    }

    /// From a `Fixed` matrix.
    pub(crate) fn from_mat3(m: &Mat3) -> Self {
        let mut out = Self::ZERO;
        for i in 0..3 {
            for j in 0..3 {
                out.m[i][j] = sat(bits(mat_el(m, i, j)) << 16);
            }
        }
        out
    }

    /// The inverse, or zero when the matrix is singular.
    ///
    /// The entries are normalised to about 30 significant bits first, so a
    /// tensor of a ten-gram part and one of a ten-tonne hull invert with the
    /// same relative accuracy.
    pub(crate) fn inverse(&self) -> Self {
        let mut mx = 0u64;
        for row in &self.m {
            for el in row {
                mx = mx.max(el.unsigned_abs());
            }
        }
        if mx == 0 {
            return Self::ZERO;
        }
        // Bring the largest entry to bit 30.
        let s = mx.leading_zeros() as i32 - 33;
        let n = |i: usize, j: usize| -> i128 {
            let v = i128::from(self.m[i][j]);
            if s >= 0 { v << s } else { v >> -s }
        };
        let c00 = n(1, 1) * n(2, 2) - n(1, 2) * n(2, 1);
        let c01 = n(1, 2) * n(2, 0) - n(1, 0) * n(2, 2);
        let c02 = n(1, 0) * n(2, 1) - n(1, 1) * n(2, 0);
        let det = n(0, 0) * c00 + n(0, 1) * c01 + n(0, 2) * c02;
        if det == 0 {
            return Self::ZERO;
        }
        let adj = [
            [
                c00,
                n(0, 2) * n(2, 1) - n(0, 1) * n(2, 2),
                n(0, 1) * n(1, 2) - n(0, 2) * n(1, 1),
            ],
            [
                c01,
                n(0, 0) * n(2, 2) - n(0, 2) * n(2, 0),
                n(0, 2) * n(1, 0) - n(0, 0) * n(1, 2),
            ],
            [
                c02,
                n(0, 1) * n(2, 0) - n(0, 0) * n(2, 1),
                n(0, 0) * n(1, 1) - n(0, 1) * n(1, 0),
            ],
        ];
        // inverse (Q32) = adj / det * 2^(s + 64); done as (adj << 62) / det, then << (s + 2).
        let rest = s + 2;
        let mut out = Self::ZERO;
        for i in 0..3 {
            for j in 0..3 {
                let q = (adj[i][j] << 62) / det;
                let v = if rest >= 0 {
                    if q.unsigned_abs().leading_zeros() as i32 <= rest + 64 {
                        if q >= 0 {
                            i128::from(i64::MAX)
                        } else {
                            i128::from(i64::MIN)
                        }
                    } else {
                        q << rest
                    }
                } else {
                    q >> -rest
                };
                out.m[i][j] = sat(v);
            }
        }
        out
    }
}

/// The rotation vector (axis times angle, radians) that takes `from` to `to`,
/// expressed in the frame both are expressed in: `to = exp(v) * from`.
pub(crate) fn rotation_between(from: Quat, to: Quat) -> Vec3 {
    let d = (to * from.conjugate()).normalize();
    let d = if d.w < Fixed::ZERO { -d } else { d };
    d.to_scaled_axis()
}

/// A unit quaternion widened to 62 fractional bits per component (x, y, z, w).
pub(crate) fn fine_quat(q: Quat) -> [i64; 4] {
    [
        q.x.to_bits() << 46,
        q.y.to_bits() << 46,
        q.z.to_bits() << 46,
        q.w.to_bits() << 46,
    ]
}

/// A 62-bit quaternion rounded to the 16-bit public type.
pub(crate) fn coarse_quat(q: [i64; 4]) -> Quat {
    let c = |v: i64| Fixed::from_bits(shr_round(i128::from(v), 46));
    Quat::new(c(q[0]), c(q[1]), c(q[2]), c(q[3]))
}

/// Advances a 62-bit orientation by the world angular velocity `w` (rad/s) over `h` seconds.
///
/// The public quaternion has sixteen fractional bits, so a turn of less than about
/// 3e-5 rad cannot change it: at 240 substeps a second, anything slower than roughly
/// half a degree per second would simply not happen, and a body rocking that slowly
/// would never settle or fall. The solver therefore carries the orientation at 62 bits
/// and rounds it for everything else.
///
/// Uses the second-order expansion of the exponential map followed by one Newton step of
/// renormalisation, which is exact to well below a 62-bit step for the small angles of a
/// substep; a large turn (more than about 0.05 rad in the substep) goes through the
/// exact 16-bit routine instead, where the lost bits no longer matter.
pub(crate) fn integrate_fine(q: [i64; 4], w: Vec3, h: Fixed) -> [i64; 4] {
    // Half the rotation vector, at 32 fractional bits.
    let half = [
        (bits(w.x) * bits(h)) >> 1,
        (bits(w.y) * bits(h)) >> 1,
        (bits(w.z) * bits(h)) >> 1,
    ];
    let limit = 1i128 << 27; // 1/32 rad of half angle
    if half.iter().any(|c| c.abs() > limit) {
        return fine_quat(coarse_quat(q).integrate(w, h));
    }
    // d = (half, 1 - |half|^2 / 2) at 62 bits.
    let d = [half[0] << 30, half[1] << 30, half[2] << 30];
    let sq = (half[0] * half[0] + half[1] * half[1] + half[2] * half[2]) >> 2; // Q62 of |half|^2
    let dw = (1i128 << 62) - (sq >> 1);
    let (x, y, z, s) = (
        i128::from(q[0]),
        i128::from(q[1]),
        i128::from(q[2]),
        i128::from(q[3]),
    );
    let m = |a: i128, b: i128| (a * b) >> 62;
    // d * q: the world-space increment applied on the left.
    let mut out = [
        m(dw, x) + m(d[0], s) + m(d[1], z) - m(d[2], y),
        m(dw, y) - m(d[0], z) + m(d[1], s) + m(d[2], x),
        m(dw, z) + m(d[0], y) - m(d[1], x) + m(d[2], s),
        m(dw, s) - m(d[0], x) - m(d[1], y) - m(d[2], z),
    ];
    // One Newton step toward unit length: q *= (3 - |q|^2) / 2.
    let norm_sq = (out[0] * out[0] + out[1] * out[1] + out[2] * out[2] + out[3] * out[3]) >> 62;
    let scale = ((3i128 << 62) - norm_sq) >> 1;
    for c in &mut out {
        *c = (*c * scale) >> 62;
    }
    [sat(out[0]), sat(out[1]), sat(out[2]), sat(out[3])]
}

/// FNV-1a, the hash every digest in this crate is built from.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Fnv(pub u64);

impl Fnv {
    pub(crate) fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    pub(crate) fn u64(&mut self, v: u64) {
        for b in v.to_le_bytes() {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    pub(crate) fn u32(&mut self, v: u32) {
        self.u64(u64::from(v));
    }

    pub(crate) fn i64(&mut self, v: i64) {
        self.u64(v as u64);
    }

    pub(crate) fn bool(&mut self, v: bool) {
        self.u64(u64::from(v));
    }

    pub(crate) fn fixed(&mut self, v: Fixed) {
        self.i64(v.to_bits());
    }

    pub(crate) fn vec3(&mut self, v: Vec3) {
        self.fixed(v.x);
        self.fixed(v.y);
        self.fixed(v.z);
    }

    pub(crate) fn quat(&mut self, q: Quat) {
        self.fixed(q.x);
        self.fixed(q.y);
        self.fixed(q.z);
        self.fixed(q.w);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reciprocal_of_a_non_positive_value_is_zero() {
        assert_eq!(
            Hi::recip_of(Fixed::from_int(4)).to_fixed(),
            Fixed::from_ratio(1, 4)
        );
        assert_eq!(Hi::recip_of(Fixed::ZERO), Hi::ZERO);
        assert_eq!(Hi::recip_of(-Fixed::ONE), Hi::ZERO);
    }

    #[test]
    fn a_singular_tensor_inverts_to_zero_and_a_near_singular_one_saturates() {
        // Rank one: every row the same.
        let one = Hi::from_fixed(Fixed::ONE).0;
        let singular = HiMat3 { m: [[one; 3]; 3] };
        assert_eq!(singular.inverse().m, HiMat3::ZERO.m);

        // diag(2^-32, 2^-32, 2^-32) kg m^2: the inverse, 2^32, is past what the format
        // holds, so every entry saturates with its sign.
        let tiny = HiMat3::diagonal(Hi(1), Hi(1), Hi(1)).inverse();
        assert_eq!(tiny.m[0][0], i64::MAX);
        assert_eq!(tiny.m[2][2], i64::MAX);
        assert_eq!(tiny.m[0][1], 0);
        let negative = HiMat3::diagonal(Hi(-1), Hi(1), Hi(1)).inverse();
        assert_eq!(negative.m[0][0], i64::MIN);
    }
}
