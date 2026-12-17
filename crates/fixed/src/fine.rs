//! A finer scalar for small magnitudes: reciprocals, coefficients, slow
//! accumulators.
//!
//! # Why a second format
//!
//! [`Fixed`] trades fractional bits for range, and that is the right trade
//! for positions and velocities. It is the wrong one for a reciprocal. The
//! inverse mass of a one-tonne body is 0.001 — 65.5 raw units of a `Fixed`,
//! so it is rounded to one part in 131, and the body then responds to every
//! impulse as though it weighed up to 0.8% more or less than it does. An
//! inverse inertia is worse.
//!
//! [`Fine`] is the same idea with the point moved: Q31.32. It holds 0.001 to
//! four parts in a million and still reaches two thousand million. Products
//! of a `Fine` and a `Fixed` come back as a `Fixed` rounded once, so
//! positions, velocities and impulses stay in the format the rest of a
//! simulation is written in, and only the coefficients are carried finer.

use core::iter::Sum;
use core::ops::{Add, AddAssign, Mul, Neg, Sub, SubAssign};

use crate::numeric::round_shift_by;
use crate::raw::{excess, ratio_shifted};
use crate::scalar::narrow;
use crate::{Fixed, Mat3, Vec3, saturation};

/// Fractional bits of a [`Fine`].
const FRAC_BITS: u32 = 32;

/// A fine-grained fixed-point number: Q31.32 in an `i64`.
///
/// # Contract
///
/// - **Resolution 2⁻³² ≈ 2.3 × 10⁻¹⁰; range ±2³¹ ≈ ±2.1 × 10⁹.**
/// - Saturating and counted, rounding to nearest with ties away from zero,
///   deterministic and target-independent — the same rules as [`Fixed`].
/// - `Ord`, `Eq` and `Hash` are those of the underlying integer.
///
/// Use it for the quantities a simulation multiplies *by*: inverse masses,
/// inverse inertias, compliances, per-step decay factors. Keep state in
/// [`Fixed`].
///
/// # Example
///
/// ```
/// use renew_fixed::{Fine, Fixed};
///
/// // A one-tonne body pushed by an impulse of 50 000.
/// let inverse_mass = Fine::recip_of(Fixed::from_int(1000));
/// let impulse = Fixed::from_int(50_000);
/// assert_eq!(inverse_mass.mul_fixed(impulse), Fixed::from_int(50));
///
/// // The same through a `Fixed` reciprocal is nearly half a unit out.
/// let coarse = Fixed::from_int(1000).recip() * impulse;
/// assert!((coarse - Fixed::from_int(50)).abs() > Fixed::from_ratio(1, 4));
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct Fine(i64);

impl Fine {
    /// Zero.
    pub const ZERO: Self = Self(0);
    /// One.
    pub const ONE: Self = Self(1 << FRAC_BITS);
    /// The smallest representable value.
    pub const MIN: Self = Self(i64::MIN);
    /// The largest representable value.
    pub const MAX: Self = Self(i64::MAX);
    /// The smallest step between two values: 2⁻³².
    pub const EPSILON: Self = Self(1);

    /// The raw Q31.32 pattern, for serialisation and digests.
    #[must_use]
    #[inline]
    pub const fn from_bits(raw: i64) -> Self {
        Self(raw)
    }

    /// The raw pattern back out.
    #[must_use]
    #[inline]
    pub const fn to_bits(self) -> i64 {
        self.0
    }

    /// A ratio of two integers, rounded to nearest: `from_ratio(1, 1000)` is
    /// a thousandth to four parts in a million. Saturates if it does not
    /// fit; a zero denominator saturates by the sign of the numerator.
    #[must_use]
    pub fn from_ratio(numerator: i64, denominator: i64) -> Self {
        if denominator == 0 {
            if numerator == 0 {
                return Self::ZERO;
            }
            saturation::record();
            return if numerator > 0 { Self::MAX } else { Self::MIN };
        }
        Self(narrow(ratio_shifted(
            i128::from(numerator),
            i128::from(denominator),
            32,
        )))
    }

    /// The same value at the finer scale. Exact; saturates (and counts)
    /// beyond ±2³¹.
    #[must_use]
    #[inline]
    pub fn from_fixed(value: Fixed) -> Self {
        Self(narrow(i128::from(value.to_bits()) << 16))
    }

    /// Rounded to a [`Fixed`].
    #[must_use]
    #[inline]
    pub fn to_fixed(self) -> Fixed {
        Fixed::from_bits(narrow(round_shift_by(i128::from(self.0), 16)))
    }

    /// `1 / value`, rounded to nearest. The reciprocal of zero saturates to
    /// [`Fine::MAX`] and is counted; see [`Fine::recip_of_or_zero`] for the
    /// convention an inverse mass uses.
    #[must_use]
    pub fn recip_of(value: Fixed) -> Self {
        if value == Fixed::ZERO {
            saturation::record();
            return Self::MAX;
        }
        Self(narrow(ratio_shifted(1, i128::from(value.to_bits()), 48)))
    }

    /// `1 / value`, or zero when `value` is zero or negative: the inverse
    /// mass of a body that cannot be moved.
    #[must_use]
    pub fn recip_of_or_zero(value: Fixed) -> Self {
        if value <= Fixed::ZERO {
            Self::ZERO
        } else {
            Self::recip_of(value)
        }
    }

    /// `1 / self` as a [`Fixed`], rounded to nearest: an effective mass from
    /// a sum of inverse masses. The reciprocal of zero saturates and is
    /// counted.
    #[must_use]
    pub fn recip_to_fixed(self) -> Fixed {
        if self.0 == 0 {
            saturation::record();
            return Fixed::MAX;
        }
        Fixed::from_bits(narrow(ratio_shifted(1, i128::from(self.0), 48)))
    }

    /// `1 / self`, rounded to nearest. The reciprocal of zero saturates and
    /// is counted.
    #[must_use]
    pub fn recip(self) -> Self {
        if self.0 == 0 {
            saturation::record();
            return Self::MAX;
        }
        Self(narrow(ratio_shifted(1, i128::from(self.0), 64)))
    }

    /// `self · factor` as a [`Fixed`], rounded once: an impulse times an
    /// inverse mass, as the change in velocity it is.
    #[must_use]
    #[inline]
    pub fn mul_fixed(self, factor: Fixed) -> Fixed {
        Fixed::from_bits(narrow(round_shift_by(
            i128::from(self.0) * i128::from(factor.to_bits()),
            32,
        )))
    }

    /// `self · factor`, keeping thirty-two fractional bits.
    #[must_use]
    #[inline]
    pub fn scale(self, factor: Fixed) -> Self {
        Self(narrow(round_shift_by(
            i128::from(self.0) * i128::from(factor.to_bits()),
            16,
        )))
    }

    /// `self / divisor`, or `None` for a zero divisor. Saturates if the
    /// quotient does not fit.
    #[must_use]
    pub fn checked_div(self, divisor: Self) -> Option<Self> {
        if divisor.0 == 0 {
            return None;
        }
        Some(Self(narrow(ratio_shifted(
            i128::from(self.0),
            i128::from(divisor.0),
            32,
        ))))
    }

    /// The square root, floored; zero for a negative value.
    #[must_use]
    pub fn sqrt(self) -> Self {
        if self.0 <= 0 {
            return Self::ZERO;
        }
        let root = (u128::from(self.0.unsigned_abs()) << FRAC_BITS).isqrt();
        Self(i64::try_from(root).unwrap_or(i64::MAX))
    }

    /// Absolute value, saturating at the bottom of the range.
    #[must_use]
    #[inline]
    pub fn abs(self) -> Self {
        Self(narrow(i128::from(self.0).abs()))
    }

    /// The smaller of two values.
    #[must_use]
    #[inline]
    pub const fn min(self, other: Self) -> Self {
        if self.0 < other.0 { self } else { other }
    }

    /// The larger of two values.
    #[must_use]
    #[inline]
    pub const fn max(self, other: Self) -> Self {
        if self.0 > other.0 { self } else { other }
    }

    /// As an `f64`. **Import and presentation only.** Exact below 2⁵³ raw.
    #[must_use]
    pub fn to_f64(self) -> f64 {
        if self.0 == 0 {
            return 0.0;
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "rounding to the nearest double is the documented behaviour"
        )]
        let scaled = self.0 as f64;
        // At least 1 in magnitude, so taking 32 from the exponent field
        // divides by 2³² exactly.
        f64::from_bits(scaled.to_bits() - (32 << 52))
    }
}

impl Add for Fine {
    type Output = Self;
    #[inline]
    fn add(self, other: Self) -> Self {
        Self(narrow(i128::from(self.0) + i128::from(other.0)))
    }
}

impl Sub for Fine {
    type Output = Self;
    #[inline]
    fn sub(self, other: Self) -> Self {
        Self(narrow(i128::from(self.0) - i128::from(other.0)))
    }
}

impl Neg for Fine {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        Self(narrow(-i128::from(self.0)))
    }
}

impl Mul for Fine {
    type Output = Self;
    /// Rounded to nearest, ties away from zero; saturating.
    #[inline]
    fn mul(self, other: Self) -> Self {
        Self(narrow(round_shift_by(
            i128::from(self.0) * i128::from(other.0),
            FRAC_BITS,
        )))
    }
}

impl AddAssign for Fine {
    #[inline]
    fn add_assign(&mut self, other: Self) {
        *self = *self + other;
    }
}

impl SubAssign for Fine {
    #[inline]
    fn sub_assign(&mut self, other: Self) {
        *self = *self - other;
    }
}

impl Sum for Fine {
    #[inline]
    fn sum<I: Iterator<Item = Self>>(iter: I) -> Self {
        iter.fold(Self::ZERO, |total, value| total + value)
    }
}

impl From<Fixed> for Fine {
    /// [`Fine::from_fixed`].
    #[inline]
    fn from(value: Fixed) -> Self {
        Self::from_fixed(value)
    }
}

/// Three [`Fine`] components: an inverse inertia applied to a direction, or
/// the diagonal of one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FineVec3 {
    /// The x component.
    pub x: Fine,
    /// The y component.
    pub y: Fine,
    /// The z component.
    pub z: Fine,
}

impl FineVec3 {
    /// All zero.
    pub const ZERO: Self = Self::splat(Fine::ZERO);

    /// From components.
    #[must_use]
    #[inline]
    pub const fn new(x: Fine, y: Fine, z: Fine) -> Self {
        Self { x, y, z }
    }

    /// The same value in every component.
    #[must_use]
    #[inline]
    pub const fn splat(value: Fine) -> Self {
        Self::new(value, value, value)
    }

    /// The same vector at the finer scale.
    #[must_use]
    #[inline]
    pub fn from_vec3(v: Vec3) -> Self {
        Self::new(
            Fine::from_fixed(v.x),
            Fine::from_fixed(v.y),
            Fine::from_fixed(v.z),
        )
    }

    /// Rounded to a [`Vec3`].
    #[must_use]
    #[inline]
    pub fn to_vec3(self) -> Vec3 {
        Vec3::new(self.x.to_fixed(), self.y.to_fixed(), self.z.to_fixed())
    }

    /// The componentwise reciprocal of a vector, zero where the component is
    /// zero or negative: principal moments of inertia to their inverses.
    #[must_use]
    pub fn recip_of_or_zero(v: Vec3) -> Self {
        Self::new(
            Fine::recip_of_or_zero(v.x),
            Fine::recip_of_or_zero(v.y),
            Fine::recip_of_or_zero(v.z),
        )
    }

    /// The raw patterns, widened.
    #[inline]
    fn raw(self) -> [i128; 3] {
        [
            i128::from(self.x.to_bits()),
            i128::from(self.y.to_bits()),
            i128::from(self.z.to_bits()),
        ]
    }

    /// `self · v`, keeping thirty-two fractional bits: summed at full width
    /// and rounded once.
    #[must_use]
    #[inline]
    pub fn dot(self, v: Vec3) -> Fine {
        let (a, b) = (self.raw(), crate::raw::raw(v));
        Fine(narrow(round_shift_by(
            sum3([a[0] * b[0], a[1] * b[1], a[2] * b[2]]),
            16,
        )))
    }

    /// Each component times `factor`, as a [`Vec3`].
    #[must_use]
    #[inline]
    pub fn mul_fixed(self, factor: Fixed) -> Vec3 {
        Vec3::new(
            self.x.mul_fixed(factor),
            self.y.mul_fixed(factor),
            self.z.mul_fixed(factor),
        )
    }

    /// Componentwise product with a [`Vec3`], as a [`Vec3`]: a diagonal
    /// inverse inertia applied to an angular impulse.
    #[must_use]
    #[inline]
    pub fn component_mul(self, v: Vec3) -> Vec3 {
        Vec3::new(
            self.x.mul_fixed(v.x),
            self.y.mul_fixed(v.y),
            self.z.mul_fixed(v.z),
        )
    }
}

impl Add for FineVec3 {
    type Output = Self;
    #[inline]
    fn add(self, other: Self) -> Self {
        Self::new(self.x + other.x, self.y + other.y, self.z + other.z)
    }
}

impl Sub for FineVec3 {
    type Output = Self;
    #[inline]
    fn sub(self, other: Self) -> Self {
        Self::new(self.x - other.x, self.y - other.y, self.z - other.z)
    }
}

/// The sum of three products, saturating rather than wrapping.
#[inline]
const fn sum3(terms: [i128; 3]) -> i128 {
    terms[0].saturating_add(terms[1]).saturating_add(terms[2])
}

/// A 3×3 matrix of [`Fine`] elements, stored as three columns: an inverse
/// inertia tensor, or any small linear map whose elements are too small for
/// a [`Mat3`] to hold well.
///
/// Column vectors, as for [`Mat3`]. Products with a [`Vec3`] are summed at
/// full width and rounded once.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FineMat3 {
    /// The columns.
    pub cols: [FineVec3; 3],
}

impl Default for FineMat3 {
    /// The identity, as for [`Mat3`].
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl FineMat3 {
    /// The zero map.
    pub const ZERO: Self = Self::from_cols(FineVec3::ZERO, FineVec3::ZERO, FineVec3::ZERO);
    /// The identity map.
    pub const IDENTITY: Self = Self::from_diagonal(FineVec3::splat(Fine::ONE));

    /// From three columns.
    #[must_use]
    pub const fn from_cols(x: FineVec3, y: FineVec3, z: FineVec3) -> Self {
        Self { cols: [x, y, z] }
    }

    /// A diagonal matrix: a principal-axis inverse inertia.
    #[must_use]
    pub const fn from_diagonal(d: FineVec3) -> Self {
        Self::from_cols(
            FineVec3::new(d.x, Fine::ZERO, Fine::ZERO),
            FineVec3::new(Fine::ZERO, d.y, Fine::ZERO),
            FineVec3::new(Fine::ZERO, Fine::ZERO, d.z),
        )
    }

    /// The same matrix at the finer scale.
    #[must_use]
    pub fn from_mat3(m: &Mat3) -> Self {
        Self {
            cols: m.cols.map(FineVec3::from_vec3),
        }
    }

    /// Rounded to a [`Mat3`].
    #[must_use]
    pub fn to_mat3(&self) -> Mat3 {
        Mat3 {
            cols: self.cols.map(FineVec3::to_vec3),
        }
    }

    /// The inverse of a [`Mat3`], kept at thirty-two fractional bits: an
    /// inertia tensor to its inverse without rounding the small elements
    /// away. `None` for a matrix with no volume.
    ///
    /// The exact adjugate over the exact determinant, one rounding per
    /// element.
    #[must_use]
    pub fn inverse_of(m: &Mat3) -> Option<Self> {
        let raw = m.cols.map(crate::raw::raw);
        // 38-bit elements keep the cofactors under 2^77 and the determinant
        // under 2^117. Each column is scaled by its own power, which scales
        // the same row of the inverse and is restored exactly, so a large
        // diagonal element does not round the small ones away.
        let shifts = raw.map(|column| excess(&[column], 38));
        let [a, b, c] = [0, 1, 2]
            .map(|i| raw[i].map(|element| crate::numeric::round_shift_by(element, shifts[i])));
        let cofactors = [
            crate::raw::cross(b, c),
            crate::raw::cross(c, a),
            crate::raw::cross(a, b),
        ];
        let determinant = crate::raw::dot(a, cofactors[0]);
        if determinant == 0 {
            return None;
        }
        // At the scaled size the adjugate is Q32 and the determinant Q48;
        // row `r` of the result is wanted at Q32 of the unscaled matrix.
        let element = |row: usize, cofactor: i128| {
            let up = 48 - i32::try_from(shifts[row]).unwrap_or(0);
            Fine(narrow(ratio_shifted(cofactor, determinant, up)))
        };
        // The inverse's column `i`, row `j` is the cofactor of the
        // original's column `j`, row `i`; `cross(b, c)[j]` is the cofactor
        // of column 0, row `j`.
        let column = |index: usize| {
            FineVec3::new(
                element(0, cofactors[0][index]),
                element(1, cofactors[1][index]),
                element(2, cofactors[2][index]),
            )
        };
        Some(Self::from_cols(column(0), column(1), column(2)))
    }

    /// Row `i` of the raw matrix, widened.
    #[inline]
    fn row(&self, i: usize) -> [i128; 3] {
        [
            self.cols[0].raw()[i],
            self.cols[1].raw()[i],
            self.cols[2].raw()[i],
        ]
    }

    /// `self · v` as a [`Vec3`]: an inverse inertia applied to an angular
    /// impulse, as the change in angular velocity it is.
    #[must_use]
    #[inline]
    pub fn mul_vec(&self, v: Vec3) -> Vec3 {
        let v = crate::raw::raw(v);
        let component = |i: usize| {
            let row = self.row(i);
            Fixed::from_bits(narrow(round_shift_by(
                sum3([row[0] * v[0], row[1] * v[1], row[2] * v[2]]),
                32,
            )))
        };
        Vec3::new(component(0), component(1), component(2))
    }

    /// `self · v`, keeping thirty-two fractional bits: the form to dot with
    /// a constraint direction when building an effective mass.
    #[must_use]
    #[inline]
    pub fn mul_vec_fine(&self, v: Vec3) -> FineVec3 {
        let v = crate::raw::raw(v);
        let component = |i: usize| {
            let row = self.row(i);
            Fine(narrow(round_shift_by(
                sum3([row[0] * v[0], row[1] * v[1], row[2] * v[2]]),
                16,
            )))
        };
        FineVec3::new(component(0), component(1), component(2))
    }

    /// `rotation · self · rotationᵀ`: a body-frame inverse inertia in the
    /// world frame. Both products are summed at full width; each element is
    /// rounded twice in all.
    ///
    /// `rotation` is expected to be a rotation matrix; its elements are
    /// bounded to ±2¹⁵ so the sums cannot leave the word.
    #[must_use]
    pub fn similarity(&self, rotation: &Mat3) -> Self {
        let bound = 1i128 << 31;
        let r = rotation
            .cols
            .map(|column| crate::raw::raw(column).map(|element| element.clamp(-bound, bound)));
        // r[col][row]; (R·M)[row i][col j] = Σₖ R[i][k]·M[k][j], at Q32.
        let mut half = [[0i128; 3]; 3];
        for (i, half_row) in half.iter_mut().enumerate() {
            for (j, element) in half_row.iter_mut().enumerate() {
                let column = self.cols[j].raw();
                *element = round_shift_by(
                    sum3([
                        r[0][i] * column[0],
                        r[1][i] * column[1],
                        r[2][i] * column[2],
                    ]),
                    16,
                );
            }
        }
        // ((R·M)·Rᵀ)[i][j] = Σₖ (R·M)[i][k]·R[j][k].
        let element = |i: usize, j: usize| {
            Fine(narrow(round_shift_by(
                sum3([
                    half[i][0].saturating_mul(r[0][j]),
                    half[i][1].saturating_mul(r[1][j]),
                    half[i][2].saturating_mul(r[2][j]),
                ]),
                16,
            )))
        };
        let column = |j: usize| FineVec3::new(element(0, j), element(1, j), element(2, j));
        Self::from_cols(column(0), column(1), column(2))
    }

    /// Every element times `factor`.
    #[must_use]
    #[inline]
    pub fn scale(&self, factor: Fixed) -> Self {
        Self {
            cols: self.cols.map(|column| {
                FineVec3::new(
                    column.x.scale(factor),
                    column.y.scale(factor),
                    column.z.scale(factor),
                )
            }),
        }
    }
}

impl Add for FineMat3 {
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

impl Sub for FineMat3 {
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
