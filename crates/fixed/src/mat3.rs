//! 3×3 matrices: rotations in matrix form, inertia tensors, and the small
//! linear systems a constraint solver inverts.

use core::ops::{Add, Mul, Sub};

use crate::scalar::{narrow, round_div_i128};
use crate::{Fixed, Quat, Vec3};

/// A 3×3 matrix, stored as three columns.
///
/// # Contract
///
/// - **Column vectors**: `m * v` is the linear map applied to `v`, and
///   `a * b` applies `b` first.
/// - **Every element of a product is a full-width sum rounded once**, not
///   three rounded products added — so `m * v` is within half a unit of the
///   exact result per component.
/// - Saturating and deterministic, like the scalar it is made of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Mat3 {
    /// The columns: the images of the x, y and z axes.
    pub cols: [Vec3; 3],
}

impl Default for Mat3 {
    /// The identity.
    #[inline]
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Mat3 {
    /// The identity map.
    pub const IDENTITY: Self = Self::from_cols(Vec3::X, Vec3::Y, Vec3::Z);
    /// The zero map.
    pub const ZERO: Self = Self::from_cols(Vec3::ZERO, Vec3::ZERO, Vec3::ZERO);

    /// From three columns.
    #[must_use]
    #[inline]
    pub const fn from_cols(x: Vec3, y: Vec3, z: Vec3) -> Self {
        Self { cols: [x, y, z] }
    }

    /// From three rows.
    #[must_use]
    #[inline]
    pub const fn from_rows(x: Vec3, y: Vec3, z: Vec3) -> Self {
        Self::from_cols(
            Vec3::new(x.x, y.x, z.x),
            Vec3::new(x.y, y.y, z.y),
            Vec3::new(x.z, y.z, z.z),
        )
    }

    /// A diagonal matrix: a scale, or a principal-axis inertia tensor.
    #[must_use]
    #[inline]
    pub const fn from_diagonal(d: Vec3) -> Self {
        Self::from_cols(
            Vec3::new(d.x, Fixed::ZERO, Fixed::ZERO),
            Vec3::new(Fixed::ZERO, d.y, Fixed::ZERO),
            Vec3::new(Fixed::ZERO, Fixed::ZERO, d.z),
        )
    }

    /// The rotation matrix of a unit quaternion.
    #[must_use]
    #[inline]
    pub fn from_quat(q: Quat) -> Self {
        q.to_mat3()
    }

    /// The cross-product matrix of `v`: `skew(v) * w == v.cross(w)`.
    #[must_use]
    #[inline]
    pub fn skew(v: Vec3) -> Self {
        Self::from_cols(
            Vec3::new(Fixed::ZERO, v.z, -v.y),
            Vec3::new(-v.z, Fixed::ZERO, v.x),
            Vec3::new(v.y, -v.x, Fixed::ZERO),
        )
    }

    /// The outer product `a bᵀ`: `outer(a, b) * v == a * b.dot(v)`.
    #[must_use]
    #[inline]
    pub fn outer(a: Vec3, b: Vec3) -> Self {
        Self::from_cols(a * b.x, a * b.y, a * b.z)
    }

    /// Rows and columns exchanged. For a rotation, the inverse — exactly.
    #[must_use]
    #[inline]
    pub const fn transpose(self) -> Self {
        let [x, y, z] = self.cols;
        Self::from_rows(x, y, z)
    }

    /// Row `i` (0, 1 or 2).
    ///
    /// # Panics
    ///
    /// If `i` is not 0, 1 or 2.
    #[must_use]
    #[inline]
    pub const fn row(self, i: usize) -> Vec3 {
        assert!(i < 3, "Mat3::row needs an index below three");
        let [x, y, z] = self.cols;
        match i {
            0 => Vec3::new(x.x, y.x, z.x),
            1 => Vec3::new(x.y, y.y, z.y),
            _ => Vec3::new(x.z, y.z, z.z),
        }
    }

    /// Column `i` (0, 1 or 2).
    ///
    /// # Panics
    ///
    /// If `i` is not 0, 1 or 2.
    #[must_use]
    #[inline]
    pub const fn col(self, i: usize) -> Vec3 {
        assert!(i < 3, "Mat3::col needs an index below three");
        self.cols[i]
    }

    /// The diagonal, as a vector.
    #[must_use]
    #[inline]
    pub const fn diagonal(self) -> Vec3 {
        Vec3::new(self.cols[0].x, self.cols[1].y, self.cols[2].z)
    }

    /// The elements as raw integers, each column scaled down by its own
    /// power of two so that its largest element has at most 38 significant
    /// bits; and those powers.
    ///
    /// With 38-bit elements every 2×2 minor is below 2⁷⁷ and the
    /// determinant below 2¹¹⁷, so nothing in the determinant or the inverse
    /// can leave 128 bits whatever the matrix holds. Scaling a column scales
    /// the determinant and one row of the inverse by the same power, which is
    /// restored exactly, so a column only loses bits when it holds an element
    /// beyond 2³⁸ raw (4.2 million units) *and* smaller elements whose low
    /// bits fall below that column's shift. Columns of ordinary size are not
    /// scaled at all.
    fn scaled(self) -> ([[i128; 3]; 3], [u32; 3]) {
        let raw = self
            .cols
            .map(|c| [c.x.to_bits(), c.y.to_bits(), c.z.to_bits()]);
        let shifts = raw.map(|column| {
            let largest = column
                .iter()
                .map(|element| element.unsigned_abs())
                .max()
                .unwrap_or(0);
            (64 - largest.leading_zeros()).saturating_sub(38)
        });
        let mut scaled = [[0i128; 3]; 3];
        for ((target, column), shift) in scaled.iter_mut().zip(raw).zip(shifts) {
            *target =
                column.map(|element| crate::numeric::round_shift_by(i128::from(element), shift));
        }
        (scaled, shifts)
    }

    /// The sign of the exact determinant: 1, 0 or −1. Exact for every matrix
    /// whose elements are below 2³⁸ raw, however small the determinant — the
    /// mirror test for a decomposition, which a rounded [`Mat3::determinant`]
    /// cannot be once the volume is below half a raw unit.
    pub(crate) fn determinant_sign(self) -> i32 {
        let (m, _) = self.scaled();
        let cofactors = Self::cofactors(&m);
        let determinant =
            m[0][0] * cofactors[0][0] + m[0][1] * cofactors[0][1] + m[0][2] * cofactors[0][2];
        match determinant.signum() {
            1 => 1,
            -1 => -1,
            _ => 0,
        }
    }

    /// The cofactors of a raw column-major matrix, laid out so that
    /// `cofactors[i][j]` is the cofactor of the element in column `i`,
    /// row `j`.
    fn cofactors(m: &[[i128; 3]; 3]) -> [[i128; 3]; 3] {
        let [a, b, c] = *m;
        [
            [
                b[1] * c[2] - b[2] * c[1],
                b[2] * c[0] - b[0] * c[2],
                b[0] * c[1] - b[1] * c[0],
            ],
            [
                c[1] * a[2] - c[2] * a[1],
                c[2] * a[0] - c[0] * a[2],
                c[0] * a[1] - c[1] * a[0],
            ],
            [
                a[1] * b[2] - a[2] * b[1],
                a[2] * b[0] - a[0] * b[2],
                a[0] * b[1] - a[1] * b[0],
            ],
        ]
    }

    /// The determinant: the signed volume scale of the map. Computed
    /// exactly and rounded once; saturates if it does not fit.
    #[must_use]
    pub fn determinant(self) -> Fixed {
        let (m, shifts) = self.scaled();
        let cofactors = Self::cofactors(&m);
        // Q48 at the scaled size; the true determinant is 2^(Σ shifts) larger.
        let determinant =
            m[0][0] * cofactors[0][0] + m[0][1] * cofactors[0][1] + m[0][2] * cofactors[0][2];
        let restore: u32 = shifts.iter().sum();
        // One rounding: Q48 straight to Q16 with the scaling folded in.
        let rounded = crate::numeric::round_shift_by(determinant, 32u32.saturating_sub(restore));
        let restore = restore.saturating_sub(32);
        if rounded != 0 && restore >= rounded.unsigned_abs().leading_zeros() {
            crate::saturation::record();
            return if rounded > 0 { Fixed::MAX } else { Fixed::MIN };
        }
        Fixed::from_bits(narrow(rounded << restore))
    }

    /// The inverse, or `None` for a matrix with no volume.
    ///
    /// The adjugate over the determinant, both exact, with one rounding per
    /// element — so an inertia tensor of a few thousandths inverts as
    /// accurately as one of a few thousand. Exact while every element is
    /// below 2³⁸ raw (4.2 million units); beyond that each column is scaled
    /// by its own power of two, so a diagonal tensor stays exact at any
    /// spread of sizes, and only an element sharing a column with one beyond
    /// 2³⁸ raw loses its low bits. Elements too large to represent saturate
    /// and are counted.
    #[must_use]
    pub fn inverse(self) -> Option<Self> {
        let (m, shifts) = self.scaled();
        let cofactors = Self::cofactors(&m);
        let determinant =
            m[0][0] * cofactors[0][0] + m[0][1] * cofactors[0][1] + m[0][2] * cofactors[0][2];
        if determinant == 0 {
            return None;
        }
        // inverse = adjugate / determinant. At the scaled size the adjugate
        // is Q32 and the determinant Q48. Scaling column `r` of the original
        // down by 2^s scales row `r` of the inverse up by 2^s, so that row is
        // wanted at 2^(32 − s) times the quotient.
        let element = |row: usize, cofactor: i128| {
            let up = 32 - shifts[row];
            Fixed::from_bits(narrow(round_div_i128(cofactor << up, determinant)))
        };
        // The adjugate is the transpose of the cofactor matrix: the inverse's
        // column `i`, row `j` is the cofactor of the original's column `j`,
        // row `i`.
        let column = |i: usize| {
            Vec3::new(
                element(0, cofactors[0][i]),
                element(1, cofactors[1][i]),
                element(2, cofactors[2][i]),
            )
        };
        Some(Self::from_cols(column(0), column(1), column(2)))
    }

    /// The solution `x` of `self * x == b`, or `None` for a matrix with no
    /// volume.
    ///
    /// Cramer's rule on exact integers with one rounding per component — so
    /// tighter than `inverse()? * b`, which rounds the nine elements first
    /// and then the three products. The form a constraint solver wants for
    /// its 3×3 blocks.
    #[must_use]
    pub fn solve(self, b: Vec3) -> Option<Vec3> {
        let (m, shifts) = self.scaled();
        let cofactors = Self::cofactors(&m);
        let determinant =
            m[0][0] * cofactors[0][0] + m[0][1] * cofactors[0][1] + m[0][2] * cofactors[0][2];
        if determinant == 0 {
            return None;
        }
        // The right-hand side is scaled on its own: 47 bits beside 77-bit
        // cofactors keeps each sum of three products under 2^126.
        let rhs = crate::raw::raw(b);
        let rhs_shift = crate::raw::excess(&[rhs], 47);
        let rhs = crate::raw::shr(rhs, rhs_shift);
        // x = adjugate · b / determinant; the adjugate's row `i` is the
        // cofactors of the original's column `i`.
        // Component `i` of the solution is scaled by column `i`'s power.
        let component = |column: usize| {
            let up = 16 + i32::try_from(rhs_shift).unwrap_or(0)
                - i32::try_from(shifts[column]).unwrap_or(0);
            let numerator = cofactors[column][0] * rhs[0]
                + cofactors[column][1] * rhs[1]
                + cofactors[column][2] * rhs[2];
            Fixed::from_bits(narrow(crate::raw::ratio_shifted(
                numerator,
                determinant,
                up,
            )))
        };
        Some(Vec3::new(component(0), component(1), component(2)))
    }

    /// `rotation · self · rotationᵀ`: this matrix expressed in a rotated
    /// frame. For a body's local inertia tensor and its orientation, the
    /// world-space inertia tensor.
    #[must_use]
    pub fn similarity(self, rotation: &Self) -> Self {
        *rotation * self * rotation.transpose()
    }

    /// The element at `row`, `col` (each 0, 1 or 2).
    ///
    /// # Panics
    ///
    /// If either index is not 0, 1 or 2.
    #[must_use]
    #[inline]
    pub const fn at(self, row: usize, col: usize) -> Fixed {
        let column = self.col(col);
        match row {
            0 => column.x,
            1 => column.y,
            _ => {
                assert!(row < 3, "Mat3::at needs a row below three");
                column.z
            }
        }
    }

    /// The sum of the diagonal.
    #[must_use]
    #[inline]
    pub fn trace(self) -> Fixed {
        self.cols[0].x + self.cols[1].y + self.cols[2].z
    }

    /// `self` applied to `v` with the matrix transposed: for a rotation, the
    /// inverse rotation, without forming the transpose.
    #[must_use]
    #[inline]
    pub fn transpose_mul_vec(self, v: Vec3) -> Vec3 {
        Vec3::new(
            self.cols[0].dot_wide(v).saturating_narrow(),
            self.cols[1].dot_wide(v).saturating_narrow(),
            self.cols[2].dot_wide(v).saturating_narrow(),
        )
    }

    /// Componentwise absolute value: what bounds a rotated box.
    #[must_use]
    #[inline]
    pub fn abs(self) -> Self {
        Self {
            cols: self.cols.map(Vec3::abs),
        }
    }
}

/// One row of a matrix times a vector, at full width and rounded once.
#[inline]
fn row_dot(row: [Fixed; 3], vector: Vec3) -> Fixed {
    Fixed::sum_of_products([(row[0], vector.x), (row[1], vector.y), (row[2], vector.z)])
}

impl Mul<Vec3> for Mat3 {
    type Output = Vec3;
    #[inline]
    fn mul(self, v: Vec3) -> Vec3 {
        let [x, y, z] = self.cols;
        Vec3::new(
            row_dot([x.x, y.x, z.x], v),
            row_dot([x.y, y.y, z.y], v),
            row_dot([x.z, y.z, z.z], v),
        )
    }
}

impl Mul for Mat3 {
    type Output = Self;
    /// Composition: `a * b` applies `b` first.
    #[inline]
    fn mul(self, other: Self) -> Self {
        Self {
            cols: other.cols.map(|column| self * column),
        }
    }
}

impl Mul<Fixed> for Mat3 {
    type Output = Self;
    #[inline]
    fn mul(self, factor: Fixed) -> Self {
        Self {
            cols: self.cols.map(|column| column * factor),
        }
    }
}

impl Add for Mat3 {
    type Output = Self;
    #[inline]
    fn add(self, other: Self) -> Self {
        Self::from_cols(
            self.cols[0] + other.cols[0],
            self.cols[1] + other.cols[1],
            self.cols[2] + other.cols[2],
        )
    }
}

impl Sub for Mat3 {
    type Output = Self;
    #[inline]
    fn sub(self, other: Self) -> Self {
        Self::from_cols(
            self.cols[0] - other.cols[0],
            self.cols[1] - other.cols[1],
            self.cols[2] - other.cols[2],
        )
    }
}

impl core::ops::Neg for Mat3 {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        Self {
            cols: self.cols.map(|column| -column),
        }
    }
}
