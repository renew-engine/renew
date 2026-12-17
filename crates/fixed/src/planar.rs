//! The two-dimensional vocabulary: rotations, poses, boxes, rays and 2×2
//! matrices.
//!
//! # Rotation in the plane is an [`Angle`]
//!
//! In three dimensions a rotation has to be a quaternion and lives at the
//! resolution of its components. In two it is one number, and the type for
//! that number already exists: an [`Angle`] wraps exactly, composes by
//! addition with no rounding at all, and resolves 2⁻³² of a turn. So a
//! [`Transform2`] stores an `Angle`, and there is nothing to renormalise and
//! nothing that can drift.
//!
//! [`Rot2`] is what that angle becomes when it is time to rotate vectors: its
//! sine and cosine, computed once and held at thirty fractional bits, so
//! rotating a vector rounds only at the result.

use core::ops::{Add, Mul, MulAssign, Sub};

use crate::numeric::round_shift_by;
use crate::raw::{div_ceil, div_floor, excess, fixed, ratio_shifted};
use crate::trig::{ONE_Q30, sin_cos_q30};
use crate::{Angle, Fixed, Vec2, Wide};

/// A rotation in the plane, ready to apply: the sine and cosine of an angle
/// at Q30.
///
/// Build one from an [`Angle`] when a rotation is about to be applied to many
/// vectors; store the `Angle`, not this. Rotating is exact to the final
/// rounding: within half a raw unit plus a few parts in 2³⁰ of the vector's
/// length.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rot2 {
    sin: i32,
    cos: i32,
}

impl Default for Rot2 {
    /// No rotation.
    #[inline]
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Rot2 {
    /// No rotation.
    pub const IDENTITY: Self = Self {
        sin: 0,
        cos: 1 << 30,
    };

    /// The rotation by `angle`, counter-clockwise. Exact at the quarter
    /// turns.
    #[must_use]
    #[inline]
    pub fn from_angle(angle: Angle) -> Self {
        let (sin, cos) = sin_cos_q30(angle.to_bits());
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a sine or cosine at Q30 is at most 2^30 in magnitude"
        )]
        let (sin, cos) = (sin as i32, cos as i32);
        Self { sin, cos }
    }

    /// The sine, rounded to nearest.
    #[must_use]
    #[inline]
    pub fn sin(self) -> Fixed {
        crate::trig::q30_to_fixed(i64::from(self.sin))
    }

    /// The cosine, rounded to nearest.
    #[must_use]
    #[inline]
    pub fn cos(self) -> Fixed {
        crate::trig::q30_to_fixed(i64::from(self.cos))
    }

    /// The opposite rotation. Exact.
    #[must_use]
    #[inline]
    pub const fn inverse(self) -> Self {
        Self {
            sin: -self.sin,
            cos: self.cos,
        }
    }

    /// `v` rotated.
    #[must_use]
    #[inline]
    pub fn rotate(self, v: Vec2) -> Vec2 {
        let (x, y) = (v.x.to_bits(), v.y.to_bits());
        let (sin, cos) = (i64::from(self.sin), i64::from(self.cos));
        // Below 2^31 the two products and their sum fit 64 bits; the result
        // is the same either way.
        if x.unsigned_abs() < (1 << 31) && y.unsigned_abs() < (1 << 31) {
            let round = |value: i64| {
                let half = ONE_Q30 >> 1;
                Fixed::from_bits(if value >= 0 {
                    (value + half) >> 30
                } else {
                    -((-value + half) >> 30)
                })
            };
            return Vec2::new(round(x * cos - y * sin), round(x * sin + y * cos));
        }
        let (x, y, sin, cos) = (
            i128::from(x),
            i128::from(y),
            i128::from(sin),
            i128::from(cos),
        );
        Vec2::new(
            fixed(round_shift_by(x * cos - y * sin, 30)),
            fixed(round_shift_by(x * sin + y * cos, 30)),
        )
    }

    /// `v` rotated the other way: world to local.
    #[must_use]
    #[inline]
    pub fn inverse_rotate(self, v: Vec2) -> Vec2 {
        self.inverse().rotate(v)
    }

    /// Where the local x axis points.
    #[must_use]
    #[inline]
    pub fn x_axis(self) -> Vec2 {
        Vec2::new(self.cos(), self.sin())
    }

    /// Where the local y axis points.
    #[must_use]
    #[inline]
    pub fn y_axis(self) -> Vec2 {
        Vec2::new(-self.sin(), self.cos())
    }
}

/// A rigid pose in the plane: rotate, then translate.
///
/// # Contract
///
/// - **The rotation is an [`Angle`]**, so composing poses adds angles exactly
///   and a pose composed a million times is as rigid as one composed once.
/// - **`a * b` applies `b` first.**
/// - Counter-clockwise is positive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Transform2 {
    /// Where the local origin is.
    pub translation: Vec2,
    /// How far the local axes are turned.
    pub rotation: Angle,
}

impl Transform2 {
    /// At the origin, unrotated.
    pub const IDENTITY: Self = Self {
        translation: Vec2::ZERO,
        rotation: Angle::ZERO,
    };

    /// From a translation and a rotation.
    #[must_use]
    #[inline]
    pub const fn new(translation: Vec2, rotation: Angle) -> Self {
        Self {
            translation,
            rotation,
        }
    }

    /// A pure translation.
    #[must_use]
    #[inline]
    pub const fn from_translation(translation: Vec2) -> Self {
        Self::new(translation, Angle::ZERO)
    }

    /// A pure rotation about the origin.
    #[must_use]
    #[inline]
    pub const fn from_rotation(rotation: Angle) -> Self {
        Self::new(Vec2::ZERO, rotation)
    }

    /// The rotation in applicable form. Take it once when transforming many
    /// points and use [`Transform2::apply_with`].
    #[must_use]
    #[inline]
    pub fn rot(self) -> Rot2 {
        Rot2::from_angle(self.rotation)
    }

    /// A local point in the parent's space: rotated, then translated.
    #[must_use]
    #[inline]
    pub fn apply(self, point: Vec2) -> Vec2 {
        self.apply_with(self.rot(), point)
    }

    /// [`Transform2::apply`] with the rotation already prepared by
    /// [`Transform2::rot`].
    #[must_use]
    #[inline]
    pub fn apply_with(self, rot: Rot2, point: Vec2) -> Vec2 {
        rot.rotate(point) + self.translation
    }

    /// A local direction in the parent's space: rotated only.
    #[must_use]
    #[inline]
    pub fn apply_vector(self, v: Vec2) -> Vec2 {
        self.rot().rotate(v)
    }

    /// The pose that undoes this one.
    #[must_use]
    #[inline]
    pub fn inverse(self) -> Self {
        let rotation = -self.rotation;
        Self::new(
            -Rot2::from_angle(rotation).rotate(self.translation),
            rotation,
        )
    }

    /// A parent-space point in local space.
    #[must_use]
    #[inline]
    pub fn inverse_apply(self, point: Vec2) -> Vec2 {
        self.rot().inverse_rotate(point - self.translation)
    }

    /// A parent-space direction in local space.
    #[must_use]
    #[inline]
    pub fn inverse_apply_vector(self, v: Vec2) -> Vec2 {
        self.rot().inverse_rotate(v)
    }

    /// Interpolated towards `to`, `t` clamped to `[0, 1]`: the translation
    /// linearly, the rotation the short way round. Exact at both ends.
    #[must_use]
    pub fn lerp(self, to: Self, t: Fixed) -> Self {
        Self::new(
            self.translation.lerp(to.translation, t),
            self.rotation.lerp_shortest(to.rotation, t),
        )
    }

    /// Advanced by a linear velocity (units per second) and an angular
    /// velocity (radians per second, counter-clockwise) held for `dt`.
    ///
    /// The turn is formed from the full-width product, so a rotation as slow
    /// as 10⁻⁹ radians a step still accumulates instead of rounding away.
    #[must_use]
    pub fn integrate(self, linear_velocity: Vec2, angular_velocity: Fixed, dt: Fixed) -> Self {
        Self::new(
            self.translation + linear_velocity * dt,
            self.rotation + Angle::from_radians_wide(angular_velocity.wide_mul(dt)),
        )
    }

    /// Where the local x axis points.
    #[must_use]
    #[inline]
    pub fn x_axis(self) -> Vec2 {
        self.rot().x_axis()
    }

    /// Where the local y axis points.
    #[must_use]
    #[inline]
    pub fn y_axis(self) -> Vec2 {
        self.rot().y_axis()
    }

    /// As `([x, y], radians)` floats. **Import and presentation only.**
    #[must_use]
    pub fn to_f32(self) -> ([f32; 2], f32) {
        (self.translation.to_f32(), self.rotation.to_radians_f32())
    }
}

impl Mul for Transform2 {
    type Output = Self;
    /// Composition: `a * b` applies `b` first. The rotations add exactly.
    #[expect(
        clippy::suspicious_arithmetic_impl,
        reason = "composing planar rotations is adding their angles"
    )]
    #[inline]
    fn mul(self, other: Self) -> Self {
        Self::new(
            self.apply(other.translation),
            self.rotation + other.rotation,
        )
    }
}

impl MulAssign for Transform2 {
    #[inline]
    fn mul_assign(&mut self, other: Self) {
        *self = *self * other;
    }
}

impl Mul<Vec2> for Transform2 {
    type Output = Vec2;
    /// [`Transform2::apply`].
    #[inline]
    fn mul(self, point: Vec2) -> Vec2 {
        self.apply(point)
    }
}

/// A ray in the plane. See [`crate::Ray3`]: the direction need not be unit,
/// and a parameter is in units of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Ray2 {
    /// Where the ray starts.
    pub origin: Vec2,
    /// Which way it goes, and how far one unit of `t` is.
    pub direction: Vec2,
}

impl Ray2 {
    /// From an origin and a direction.
    #[must_use]
    #[inline]
    pub const fn new(origin: Vec2, direction: Vec2) -> Self {
        Self { origin, direction }
    }

    /// The ray from `start` towards `end`, with `t = 1` at `end`.
    #[must_use]
    pub fn between(start: Vec2, end: Vec2) -> Self {
        Self::new(start, end - start)
    }

    /// The point at parameter `t`.
    #[must_use]
    #[inline]
    pub fn at(self, t: Fixed) -> Vec2 {
        self.origin + self.direction * t
    }
}

/// An axis-aligned rectangle, by its two extreme corners. The planar
/// [`crate::Aabb3`]: closed, and empty when `min > max` on either axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Aabb2 {
    /// The corner with the smallest coordinates.
    pub min: Vec2,
    /// The corner with the largest coordinates.
    pub max: Vec2,
}

impl Aabb2 {
    /// The rectangle that contains nothing: the identity for
    /// [`Aabb2::union`].
    pub const EMPTY: Self = Self {
        min: Vec2::splat(Fixed::MAX),
        max: Vec2::splat(Fixed::MIN),
    };

    /// From the two extreme corners.
    #[must_use]
    #[inline]
    pub const fn new(min: Vec2, max: Vec2) -> Self {
        Self { min, max }
    }

    /// From a centre and half the size along each axis.
    #[must_use]
    pub fn from_center_half_extents(center: Vec2, half: Vec2) -> Self {
        Self::new(center - half, center + half)
    }

    /// The smallest rectangle around a set of points; empty for none.
    #[must_use]
    pub fn from_points(points: &[Vec2]) -> Self {
        points
            .iter()
            .fold(Self::EMPTY, |bound, point| bound.union_point(*point))
    }

    /// Whether the rectangle contains nothing.
    #[must_use]
    #[inline]
    pub fn is_empty(self) -> bool {
        self.min.x > self.max.x || self.min.y > self.max.y
    }

    /// The raw corners, widened so sums and differences are exact.
    fn raw_corners(self) -> ([i128; 2], [i128; 2]) {
        (
            [
                i128::from(self.min.x.to_bits()),
                i128::from(self.min.y.to_bits()),
            ],
            [
                i128::from(self.max.x.to_bits()),
                i128::from(self.max.y.to_bits()),
            ],
        )
    }

    /// The middle, each coordinate rounded down.
    #[must_use]
    #[inline]
    pub fn center(self) -> Vec2 {
        let (min, max) = self.raw_corners();
        Vec2::new(fixed((min[0] + max[0]) >> 1), fixed((min[1] + max[1]) >> 1))
    }

    /// Half the size along each axis, rounded up, so `center ± half_extents`
    /// always covers the rectangle. Zero when empty.
    #[must_use]
    #[inline]
    pub fn half_extents(self) -> Vec2 {
        let (min, max) = self.raw_corners();
        let half = |axis: usize| fixed(((max[axis] - min[axis]).max(0) + 1) >> 1);
        Vec2::new(half(0), half(1))
    }

    /// The size along each axis. Zero when empty.
    #[must_use]
    #[inline]
    pub fn size(self) -> Vec2 {
        let (min, max) = self.raw_corners();
        Vec2::new(
            fixed((max[0] - min[0]).max(0)),
            fixed((max[1] - min[1]).max(0)),
        )
    }

    /// The smallest rectangle containing both.
    #[must_use]
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self::new(
            self.min.component_min(other.min),
            self.max.component_max(other.max),
        )
    }

    /// The smallest rectangle containing this one and a point.
    #[must_use]
    #[inline]
    pub const fn union_point(self, p: Vec2) -> Self {
        Self::new(self.min.component_min(p), self.max.component_max(p))
    }

    /// The rectangle common to both, or `None` when they do not meet.
    #[must_use]
    #[inline]
    pub fn intersection(self, other: Self) -> Option<Self> {
        let common = Self::new(
            self.min.component_max(other.min),
            self.max.component_min(other.max),
        );
        if common.is_empty() {
            None
        } else {
            Some(common)
        }
    }

    /// Whether `p` is inside or on the boundary.
    #[must_use]
    #[inline]
    pub fn contains(self, p: Vec2) -> bool {
        p.x >= self.min.x && p.x <= self.max.x && p.y >= self.min.y && p.y <= self.max.y
    }

    /// Whether all of `other` is inside this rectangle.
    #[must_use]
    #[inline]
    pub fn contains_aabb(self, other: Self) -> bool {
        if self.is_empty() {
            return false;
        }
        other.is_empty() || (self.contains(other.min) && self.contains(other.max))
    }

    /// Whether the two share at least a point. Touching counts.
    #[must_use]
    #[inline]
    pub fn intersects(self, other: Self) -> bool {
        self.min.x <= other.max.x
            && self.max.x >= other.min.x
            && self.min.y <= other.max.y
            && self.max.y >= other.min.y
            && !self.is_empty()
            && !other.is_empty()
    }

    /// Grown by `margin` on every side (shrunk, for a negative margin).
    #[must_use]
    #[inline]
    pub fn expand(self, margin: Fixed) -> Self {
        let margin = Vec2::splat(margin);
        Self::new(self.min - margin, self.max + margin)
    }

    /// Moved by `delta`. An empty rectangle stays empty (and is returned as
    /// it is, so moving it cannot saturate).
    #[must_use]
    #[inline]
    pub fn translate(self, delta: Vec2) -> Self {
        if self.is_empty() {
            return self;
        }
        Self::new(self.min + delta, self.max + delta)
    }

    /// The bound of the rectangle at both ends of a move by `delta`. An
    /// empty rectangle stays empty.
    #[must_use]
    #[inline]
    pub fn swept(self, delta: Vec2) -> Self {
        self.union(self.translate(delta))
    }

    /// The point of the rectangle nearest to `p`.
    #[must_use]
    #[inline]
    pub const fn closest_point(self, p: Vec2) -> Vec2 {
        p.component_max(self.min).component_min(self.max)
    }

    /// The squared distance from `p` to the rectangle; zero inside.
    #[must_use]
    pub fn distance_squared(self, p: Vec2) -> Fixed {
        (p - self.closest_point(p))
            .length_squared_wide()
            .saturating_narrow()
    }

    /// The bound of a circle.
    #[must_use]
    pub fn from_circle(center: Vec2, radius: Fixed) -> Self {
        Self::from_center_half_extents(center, Vec2::splat(radius.max(Fixed::ZERO)))
    }

    /// The four corners, counter-clockwise from `min`.
    #[must_use]
    pub const fn corners(self) -> [Vec2; 4] {
        [
            self.min,
            Vec2::new(self.max.x, self.min.y),
            self.max,
            Vec2::new(self.min.x, self.max.y),
        ]
    }

    /// The corner furthest along `direction`: the rectangle's support point.
    #[must_use]
    pub fn support(self, direction: Vec2) -> Vec2 {
        Vec2::new(
            if direction.x > Fixed::ZERO {
                self.max.x
            } else {
                self.min.x
            },
            if direction.y > Fixed::ZERO {
                self.max.y
            } else {
                self.min.y
            },
        )
    }

    /// The axis the rectangle is longer along: 0 for x, 1 for y.
    #[must_use]
    pub fn longest_axis(self) -> usize {
        let size = self.size();
        usize::from(size.y > size.x)
    }

    /// Whether a solid circle and the rectangle share at least a point.
    /// Touching counts. The comparison is exact.
    #[must_use]
    pub fn intersects_circle(self, center: Vec2, radius: Fixed) -> bool {
        if self.is_empty() || radius < Fixed::ZERO {
            return false;
        }
        (center - self.closest_point(center)).length_squared_wide() <= radius.wide_mul(radius)
    }

    /// The enclosed area. Zero when empty; saturating.
    #[must_use]
    pub fn area(self) -> Fixed {
        let size = self.size();
        size.x * size.y
    }

    /// The length of the boundary: the cost a bounding hierarchy weighs
    /// splits by in two dimensions.
    #[must_use]
    pub fn perimeter(self) -> Fixed {
        let size = self.size();
        (size.x + size.y) * Fixed::TWO
    }

    /// The parameter interval over which a ray is inside the rectangle,
    /// clipped to `[0, max_t]`: `(entry, exit)`, or `None` for a miss.
    /// Conservative, like [`crate::Aabb3::ray_cast_range`].
    #[must_use]
    pub fn ray_cast_range(self, ray: &Ray2, max_t: Fixed) -> Option<(Fixed, Fixed)> {
        if self.is_empty() || max_t < Fixed::ZERO {
            return None;
        }
        let origin = [
            i128::from(ray.origin.x.to_bits()),
            i128::from(ray.origin.y.to_bits()),
        ];
        let direction = [
            i128::from(ray.direction.x.to_bits()),
            i128::from(ray.direction.y.to_bits()),
        ];
        let (min, max) = self.raw_corners();
        let mut entry: i128 = 0;
        let mut exit = i128::from(max_t.to_bits());
        for axis in 0..2 {
            let (start, step) = (origin[axis], direction[axis]);
            if step == 0 {
                if start < min[axis] || start > max[axis] {
                    return None;
                }
                continue;
            }
            let (low, high) = ((min[axis] - start) << 16, (max[axis] - start) << 16);
            let (near, far) = if step > 0 { (low, high) } else { (high, low) };
            entry = entry.max(div_floor(near, step));
            exit = exit.min(div_ceil(far, step));
            if entry > exit {
                return None;
            }
        }
        Some((fixed(entry), fixed(exit)))
    }

    /// Where a ray first touches the rectangle: its parameter in
    /// `[0, max_t]`, zero when the origin is inside. `None` for a miss.
    #[must_use]
    pub fn ray_cast(self, ray: &Ray2, max_t: Fixed) -> Option<Fixed> {
        self.ray_cast_range(ray, max_t).map(|(entry, _)| entry)
    }

    /// The axis-aligned bound of this rectangle after a rigid transform.
    /// Never smaller than the exact bound; an empty rectangle stays empty.
    #[must_use]
    pub fn transformed(self, transform: &Transform2) -> Self {
        if self.is_empty() {
            return self;
        }
        let rot = transform.rot();
        let unit = Fixed::EPSILON;
        let (sin, cos) = (rot.sin().abs() + unit, rot.cos().abs() + unit);
        let half = self.half_extents() + Vec2::splat(unit);
        let reach = Vec2::new(
            cos * half.x + sin * half.y + unit + unit,
            sin * half.x + cos * half.y + unit + unit,
        );
        let center = transform.apply_with(rot, self.center());
        Self::new(center - reach, center + reach)
    }
}

/// A 2×2 matrix, stored as two columns: the linear systems of planar
/// constraints, and planar inertia-like blocks.
///
/// Column vectors, as for [`crate::Mat3`]: `m * v` applies the map, `a * b`
/// applies `b` first, and every product element is a full-width sum rounded
/// once.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Mat2 {
    /// The columns: the images of the x and y axes.
    pub cols: [Vec2; 2],
}

impl Default for Mat2 {
    /// The identity.
    #[inline]
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Mat2 {
    /// The identity map.
    pub const IDENTITY: Self = Self::from_cols(Vec2::X, Vec2::Y);
    /// The zero map.
    pub const ZERO: Self = Self::from_cols(Vec2::ZERO, Vec2::ZERO);

    /// From two columns.
    #[must_use]
    #[inline]
    pub const fn from_cols(x: Vec2, y: Vec2) -> Self {
        Self { cols: [x, y] }
    }

    /// A diagonal matrix.
    #[must_use]
    #[inline]
    pub const fn from_diagonal(d: Vec2) -> Self {
        Self::from_cols(Vec2::new(d.x, Fixed::ZERO), Vec2::new(Fixed::ZERO, d.y))
    }

    /// The rotation matrix for `angle`, counter-clockwise.
    #[must_use]
    #[inline]
    pub fn from_angle(angle: Angle) -> Self {
        let rot = Rot2::from_angle(angle);
        Self::from_cols(rot.x_axis(), rot.y_axis())
    }

    /// Rows and columns exchanged.
    #[must_use]
    #[inline]
    pub const fn transpose(self) -> Self {
        let [x, y] = self.cols;
        Self::from_cols(Vec2::new(x.x, y.x), Vec2::new(x.y, y.y))
    }

    /// The elements `[a, c, b, d]` of `[[a, b], [c, d]]` as raw integers,
    /// scaled down together to at most 62 bits, and the shift applied.
    fn scaled(self) -> ([i128; 4], u32) {
        let raw = [
            i128::from(self.cols[0].x.to_bits()),
            i128::from(self.cols[0].y.to_bits()),
            i128::from(self.cols[1].x.to_bits()),
            i128::from(self.cols[1].y.to_bits()),
        ];
        let shift = excess(&[[raw[0], raw[1], raw[2]], [raw[3], 0, 0]], 62);
        (raw.map(|element| element >> shift), shift)
    }

    /// The determinant: the signed area scale of the map. Exact, rounded
    /// once; saturating.
    #[must_use]
    #[inline]
    pub fn determinant(self) -> Fixed {
        (self.cols[0].x.wide_mul(self.cols[1].y) - self.cols[0].y.wide_mul(self.cols[1].x))
            .saturating_narrow()
    }

    /// The inverse, or `None` for a matrix with no area. The exact adjugate
    /// over the exact determinant, one rounding per element.
    #[must_use]
    #[inline]
    pub fn inverse(self) -> Option<Self> {
        let ([a, c, b, d], shift) = self.scaled();
        let determinant = a * d - b * c;
        if determinant == 0 {
            return None;
        }
        // adjugate (Q16 at the scaled size) over determinant (Q32), wanted
        // at Q16 of the unscaled matrix.
        let up = 32 - i32::try_from(shift).unwrap_or(0);
        let element = |value: i128| fixed(ratio_shifted(value, determinant, up));
        Some(Self::from_cols(
            Vec2::new(element(d), element(-c)),
            Vec2::new(element(-b), element(a)),
        ))
    }

    /// The solution `x` of `self * x == rhs`, or `None` for a matrix with no
    /// area. Cramer's rule on exact integers, one rounding per component.
    #[must_use]
    pub fn solve(self, rhs: Vec2) -> Option<Vec2> {
        let ([a, c, b, d], shift) = self.scaled();
        let determinant = a * d - b * c;
        if determinant == 0 {
            return None;
        }
        let right = [i128::from(rhs.x.to_bits()), i128::from(rhs.y.to_bits()), 0];
        let right_shift = excess(&[right], 62);
        let (right_x, right_y) = (right[0] >> right_shift, right[1] >> right_shift);
        let up = 16 + i32::try_from(right_shift).unwrap_or(0) - i32::try_from(shift).unwrap_or(0);
        Some(Vec2::new(
            fixed(ratio_shifted(d * right_x - b * right_y, determinant, up)),
            fixed(ratio_shifted(a * right_y - c * right_x, determinant, up)),
        ))
    }
}

/// One row of a 2×2 matrix times a vector, at full width and rounded once.
#[inline]
fn row_dot(first: Fixed, second: Fixed, vector: Vec2) -> Fixed {
    let total: Wide = first.wide_mul(vector.x) + second.wide_mul(vector.y);
    total.saturating_narrow()
}

impl Mul<Vec2> for Mat2 {
    type Output = Vec2;
    #[inline]
    fn mul(self, v: Vec2) -> Vec2 {
        let [x, y] = self.cols;
        Vec2::new(row_dot(x.x, y.x, v), row_dot(x.y, y.y, v))
    }
}

impl Mul for Mat2 {
    type Output = Self;
    /// Composition: `a * b` applies `b` first.
    #[inline]
    fn mul(self, other: Self) -> Self {
        Self::from_cols(self * other.cols[0], self * other.cols[1])
    }
}

impl Mul<Fixed> for Mat2 {
    type Output = Self;
    #[inline]
    fn mul(self, factor: Fixed) -> Self {
        Self::from_cols(self.cols[0] * factor, self.cols[1] * factor)
    }
}

impl Add for Mat2 {
    type Output = Self;
    #[inline]
    fn add(self, other: Self) -> Self {
        Self::from_cols(self.cols[0] + other.cols[0], self.cols[1] + other.cols[1])
    }
}

impl Sub for Mat2 {
    type Output = Self;
    #[inline]
    fn sub(self, other: Self) -> Self {
        Self::from_cols(self.cols[0] - other.cols[0], self.cols[1] - other.cols[1])
    }
}

impl Angle {
    /// From a product of radians kept at full width — typically
    /// `angular_velocity.wide_mul(dt)` — wrapping. Rounded to the nearest
    /// unit of angle from all thirty-two fractional bits of the product, so
    /// a turn too small to survive narrowing to a [`Fixed`] still counts.
    #[must_use]
    pub fn from_radians_wide(radians: Wide) -> Self {
        /// 1 / 2π in Q64: a radian at Q32 times this, down 64 bits, is a
        /// binary angle unit.
        const TURNS_PER_RADIAN_Q64: i128 = 2_935_890_503_282_001_226;
        let raw = radians.to_bits();
        // Past 2³¹ radians the product below would leave the word; nothing
        // turns that far in a step, and the narrowed path still answers.
        if raw.unsigned_abs() >= (1 << 63) {
            return Self::from_radians(radians.saturating_narrow());
        }
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "wrapping is the defined behaviour for angles past a turn"
        )]
        let bits = round_shift_by(raw * TURNS_PER_RADIAN_Q64, 64) as u32;
        Self::from_bits(bits)
    }
}
