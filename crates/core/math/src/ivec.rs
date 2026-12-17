//! Integer 2D vectors: pixel positions, texture and window sizes, grid
//! cells.

use core::ops::{Add, AddAssign, Div, Mul, MulAssign, Neg, Sub, SubAssign};

use crate::Vec2;

/// A 2-component `i32` vector — a pixel position or a grid cell, which
/// may be negative. Layout: `[x, y]`, 8 bytes (`#[repr(C)]`). Ordered
/// and hashable, so it can key a map.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IVec2 {
    /// The X component.
    pub x: i32,
    /// The Y component.
    pub y: i32,
}

/// A 2-component `u32` vector — a size in pixels or texels. Layout:
/// `[x, y]`, 8 bytes (`#[repr(C)]`). Ordered and hashable.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UVec2 {
    /// The X component.
    pub x: u32,
    /// The Y component.
    pub y: u32,
}

/// The surface the two integer vectors share. Arithmetic follows the
/// integer type's own rules (overflow is a debug assertion, wrapping in
/// release); the `saturating_*` forms never overflow.
macro_rules! integer_vector {
    ($name:ident, $scalar:ty) => {
        impl $name {
            /// Both components zero.
            pub const ZERO: Self = Self { x: 0, y: 0 };
            /// Both components one.
            pub const ONE: Self = Self { x: 1, y: 1 };
            /// The unit step along X.
            pub const X: Self = Self { x: 1, y: 0 };
            /// The unit step along Y.
            pub const Y: Self = Self { x: 0, y: 1 };

            /// A vector from its components.
            #[must_use]
            pub const fn new(x: $scalar, y: $scalar) -> Self {
                Self { x, y }
            }

            /// A vector with both components equal.
            #[must_use]
            pub const fn splat(value: $scalar) -> Self {
                Self { x: value, y: value }
            }

            /// Build from `[x, y]`.
            #[must_use]
            pub const fn from_array(array: [$scalar; 2]) -> Self {
                Self {
                    x: array[0],
                    y: array[1],
                }
            }

            /// The components as `[x, y]`.
            #[must_use]
            pub const fn to_array(self) -> [$scalar; 2] {
                [self.x, self.y]
            }

            /// Component-wise minimum.
            #[must_use]
            pub fn min(self, other: Self) -> Self {
                Self::new(self.x.min(other.x), self.y.min(other.y))
            }

            /// Component-wise maximum.
            #[must_use]
            pub fn max(self, other: Self) -> Self {
                Self::new(self.x.max(other.x), self.y.max(other.y))
            }

            /// Component-wise clamp; each `low` component must not
            /// exceed its `high` counterpart.
            #[must_use]
            pub fn clamp(self, low: Self, high: Self) -> Self {
                self.max(low).min(high)
            }

            /// The smaller component.
            #[must_use]
            pub fn min_element(self) -> $scalar {
                self.x.min(self.y)
            }

            /// The larger component.
            #[must_use]
            pub fn max_element(self) -> $scalar {
                self.x.max(self.y)
            }

            /// Component-wise sum that stops at the type's limits
            /// instead of overflowing.
            #[must_use]
            pub const fn saturating_add(self, other: Self) -> Self {
                Self::new(
                    self.x.saturating_add(other.x),
                    self.y.saturating_add(other.y),
                )
            }

            /// Component-wise difference that stops at the type's
            /// limits instead of overflowing.
            #[must_use]
            pub const fn saturating_sub(self, other: Self) -> Self {
                Self::new(
                    self.x.saturating_sub(other.x),
                    self.y.saturating_sub(other.y),
                )
            }

            /// Component-wise integer division truncating toward zero, or
            /// `None` when `divisor` is zero or a component overflows
            /// (`i32::MIN / -1`). The total form of `self / divisor`,
            /// for divisors that come from data.
            #[must_use]
            pub const fn checked_div(self, divisor: $scalar) -> Option<Self> {
                match (self.x.checked_div(divisor), self.y.checked_div(divisor)) {
                    (Some(x), Some(y)) => Some(Self::new(x, y)),
                    _ => None,
                }
            }

            /// The components as floats (exact up to 2^24 in
            /// magnitude).
            #[must_use]
            pub const fn as_vec2(self) -> Vec2 {
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "pixel and grid coordinates are far below f32's exact-integer range"
                )]
                let converted = Vec2::new(self.x as f32, self.y as f32);
                converted
            }
        }

        impl Add for $name {
            type Output = Self;
            fn add(self, other: Self) -> Self {
                Self::new(self.x + other.x, self.y + other.y)
            }
        }

        impl Sub for $name {
            type Output = Self;
            fn sub(self, other: Self) -> Self {
                Self::new(self.x - other.x, self.y - other.y)
            }
        }

        impl Mul<$scalar> for $name {
            type Output = Self;
            fn mul(self, scalar: $scalar) -> Self {
                Self::new(self.x * scalar, self.y * scalar)
            }
        }

        impl Mul for $name {
            type Output = Self;
            /// Component-wise product.
            fn mul(self, other: Self) -> Self {
                Self::new(self.x * other.x, self.y * other.y)
            }
        }

        impl Div<$scalar> for $name {
            type Output = Self;
            /// Component-wise integer division, truncating toward zero.
            /// Dividing by zero panics, as it does for the scalar type,
            /// and so does `i32::MIN / -1` (the quotient overflows) —
            /// in release builds too; [`checked_div`](Self::checked_div)
            /// is the total form.
            fn div(self, scalar: $scalar) -> Self {
                Self::new(self.x / scalar, self.y / scalar)
            }
        }

        impl AddAssign for $name {
            fn add_assign(&mut self, other: Self) {
                *self = *self + other;
            }
        }

        impl SubAssign for $name {
            fn sub_assign(&mut self, other: Self) {
                *self = *self - other;
            }
        }

        impl MulAssign<$scalar> for $name {
            fn mul_assign(&mut self, scalar: $scalar) {
                *self = *self * scalar;
            }
        }

        impl From<[$scalar; 2]> for $name {
            fn from(array: [$scalar; 2]) -> Self {
                Self::from_array(array)
            }
        }

        impl From<$name> for [$scalar; 2] {
            fn from(vector: $name) -> Self {
                vector.to_array()
            }
        }

        impl From<($scalar, $scalar)> for $name {
            fn from((x, y): ($scalar, $scalar)) -> Self {
                Self::new(x, y)
            }
        }

        impl From<$name> for Vec2 {
            fn from(vector: $name) -> Self {
                vector.as_vec2()
            }
        }
    };
}

integer_vector!(IVec2, i32);
integer_vector!(UVec2, u32);

impl IVec2 {
    /// Component-wise absolute value (`i32::MIN` saturates to
    /// `i32::MAX`).
    #[must_use]
    pub const fn abs(self) -> Self {
        Self::new(self.x.saturating_abs(), self.y.saturating_abs())
    }

    /// Component-wise sign: -1, 0 or 1.
    #[must_use]
    pub const fn signum(self) -> Self {
        Self::new(self.x.signum(), self.y.signum())
    }

    /// Dot product.
    #[must_use]
    pub const fn dot(self, other: Self) -> i32 {
        self.x * other.x + self.y * other.y
    }

    /// The cell containing a point: each component rounded **down**, so
    /// cells tile across zero without a double-width cell there. Out of
    /// range saturates; NaN is zero.
    #[must_use]
    pub fn floor(point: Vec2) -> Self {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a float-to-int cast saturates, which is the documented behaviour"
        )]
        let cell = Self::new(point.x.floor() as i32, point.y.floor() as i32);
        cell
    }

    /// The nearest integer point, ties away from zero. Out of range
    /// saturates; NaN is zero.
    #[must_use]
    pub fn round(point: Vec2) -> Self {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a float-to-int cast saturates, which is the documented behaviour"
        )]
        let nearest = Self::new(point.x.round() as i32, point.y.round() as i32);
        nearest
    }

    /// Euclidean division: the quotient rounds toward negative
    /// infinity, so with [`rem_euclid`](Self::rem_euclid) a coordinate
    /// splits into a chunk index and a non-negative offset inside it.
    /// `divisor` must be positive (zero panics, like the scalar method,
    /// and so does `i32::MIN` by -1;
    /// [`checked_div_euclid`](Self::checked_div_euclid) is the total
    /// form).
    #[must_use]
    pub const fn div_euclid(self, divisor: i32) -> Self {
        Self::new(self.x.div_euclid(divisor), self.y.div_euclid(divisor))
    }

    /// The non-negative remainder of Euclidean division. `divisor`
    /// must be positive (zero panics, and so does `i32::MIN` by -1;
    /// [`checked_rem_euclid`](Self::checked_rem_euclid) is the total
    /// form).
    #[must_use]
    pub const fn rem_euclid(self, divisor: i32) -> Self {
        Self::new(self.x.rem_euclid(divisor), self.y.rem_euclid(divisor))
    }

    /// [`div_euclid`](Self::div_euclid), or `None` when `divisor` is
    /// zero or a component overflows (`i32::MIN` by `-1`).
    #[must_use]
    pub const fn checked_div_euclid(self, divisor: i32) -> Option<Self> {
        match (
            self.x.checked_div_euclid(divisor),
            self.y.checked_div_euclid(divisor),
        ) {
            (Some(x), Some(y)) => Some(Self::new(x, y)),
            _ => None,
        }
    }

    /// [`rem_euclid`](Self::rem_euclid), or `None` when `divisor` is
    /// zero or a component overflows (`i32::MIN` by `-1`).
    #[must_use]
    pub const fn checked_rem_euclid(self, divisor: i32) -> Option<Self> {
        match (
            self.x.checked_rem_euclid(divisor),
            self.y.checked_rem_euclid(divisor),
        ) {
            (Some(x), Some(y)) => Some(Self::new(x, y)),
            _ => None,
        }
    }

    /// The Manhattan (taxicab) distance to `other`, saturating at
    /// `u32::MAX`.
    #[must_use]
    pub const fn manhattan_distance(self, other: Self) -> u32 {
        self.x
            .abs_diff(other.x)
            .saturating_add(self.y.abs_diff(other.y))
    }

    /// The Chebyshev (king-move) distance to `other`.
    #[must_use]
    pub fn chebyshev_distance(self, other: Self) -> u32 {
        self.x.abs_diff(other.x).max(self.y.abs_diff(other.y))
    }

    /// As unsigned, with negative components clamped to zero.
    #[must_use]
    pub const fn as_uvec2(self) -> UVec2 {
        UVec2::new(
            if self.x < 0 {
                0
            } else {
                self.x.cast_unsigned()
            },
            if self.y < 0 {
                0
            } else {
                self.y.cast_unsigned()
            },
        )
    }
}

impl Neg for IVec2 {
    type Output = Self;
    fn neg(self) -> Self {
        Self::new(-self.x, -self.y)
    }
}

impl UVec2 {
    /// `x * y` as a `u64`: the texel count of a size, without overflow.
    #[must_use]
    pub const fn area(self) -> u64 {
        self.x as u64 * self.y as u64
    }

    /// Width over height as a float; a zero height answers 1.
    #[must_use]
    pub fn aspect(self) -> f32 {
        if self.y == 0 {
            1.0
        } else {
            let size = self.as_vec2();
            size.x / size.y
        }
    }

    /// As signed, with components above `i32::MAX` clamped to it.
    #[must_use]
    pub const fn as_ivec2(self) -> IVec2 {
        IVec2::new(
            if self.x > i32::MAX as u32 {
                i32::MAX
            } else {
                self.x.cast_signed()
            },
            if self.y > i32::MAX as u32 {
                i32::MAX
            } else {
                self.y.cast_signed()
            },
        )
    }

    /// The size of mip level `level` of an image this size: each
    /// component halved `level` times, never below one.
    #[must_use]
    pub fn mip_size(self, level: u32) -> Self {
        let halve = |value: u32| value.checked_shr(level).unwrap_or(0).max(1);
        Self::new(halve(self.x), halve(self.y))
    }

    /// The number of mip levels in a full chain for an image this size
    /// (`1 + floor(log2(max(x, y)))`; one for an empty size).
    #[must_use]
    pub fn mip_count(self) -> u32 {
        self.max_element().max(1).ilog2() + 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Divisors from data: zero and the one overflowing quotient are
    /// answered, never panicked on; hostile floats saturate.
    #[test]
    fn checked_division_is_total() {
        let a = IVec2::new(7, -9);
        assert_eq!(a.checked_div(2), Some(IVec2::new(3, -4)));
        assert_eq!(a.checked_div(0), None);
        assert_eq!(IVec2::new(i32::MIN, 1).checked_div(-1), None);
        assert_eq!(a.checked_div_euclid(4), Some(a.div_euclid(4)));
        assert_eq!(a.checked_div_euclid(0), None);
        assert_eq!(IVec2::new(i32::MIN, 1).checked_div_euclid(-1), None);
        assert_eq!(a.checked_rem_euclid(4), Some(a.rem_euclid(4)));
        assert_eq!(a.checked_rem_euclid(0), None);
        assert_eq!(UVec2::new(9, 4).checked_div(2), Some(UVec2::new(4, 2)));
        assert_eq!(UVec2::new(9, 4).checked_div(0), None);
        assert_eq!(
            IVec2::floor(Vec2::new(f32::NAN, f32::INFINITY)),
            IVec2::new(0, i32::MAX)
        );
        assert_eq!(
            IVec2::round(Vec2::new(f32::NEG_INFINITY, -0.4)),
            IVec2::new(i32::MIN, 0)
        );
    }

    #[test]
    fn integer_vectors_do_grid_arithmetic() {
        let a = IVec2::new(3, -7);
        assert_eq!(a + IVec2::ONE, IVec2::new(4, -6));
        assert_eq!(-a * 2, IVec2::new(-6, 14));
        assert_eq!(a.abs().max_element(), 7);
        assert_eq!(a.div_euclid(4), IVec2::new(0, -2));
        assert_eq!(a.rem_euclid(4), IVec2::new(3, 1));
        assert_eq!(IVec2::floor(Vec2::new(-0.5, 2.9)), IVec2::new(-1, 2));
        assert_eq!(IVec2::round(Vec2::new(-0.5, 2.4)), IVec2::new(-1, 2));
        assert_eq!(a.manhattan_distance(IVec2::ZERO), 10);
        let far = IVec2::splat(i32::MIN);
        assert_eq!(far.manhattan_distance(IVec2::splat(i32::MAX)), u32::MAX);
        assert_eq!(far.abs(), IVec2::splat(i32::MAX));
        assert_eq!(a.chebyshev_distance(IVec2::ZERO), 7);
        assert_eq!(a.as_uvec2(), UVec2::new(3, 0));
        assert_eq!(a.as_vec2(), Vec2::new(3.0, -7.0));
        assert_eq!(IVec2::from((1, 2)).to_array(), [1, 2]);
        assert!(IVec2::new(0, 5) < IVec2::new(1, 0), "ordered by x, then y");

        let size = UVec2::new(1920, 1080);
        assert_eq!(size.area(), 2_073_600);
        assert!((size.aspect() - 16.0 / 9.0).abs() < 1e-6);
        assert_eq!(size.mip_count(), 11);
        assert_eq!(size.mip_size(1), UVec2::new(960, 540));
        assert_eq!(size.mip_size(10), UVec2::new(1, 1));
        assert_eq!(size.mip_size(40), UVec2::new(1, 1));
        assert_eq!(UVec2::new(u32::MAX, 2).as_ivec2(), IVec2::new(i32::MAX, 2));
        assert_eq!(
            UVec2::ONE.saturating_sub(UVec2::new(5, 0)),
            UVec2::new(0, 1)
        );
    }
}
