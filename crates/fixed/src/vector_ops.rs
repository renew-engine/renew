//! The wider vector vocabulary: componentwise operations, safe
//! normalisation, projection, and the compound-assignment operators.

use core::ops::{AddAssign, Div, DivAssign, MulAssign, SubAssign};

use crate::raw::{cross, dot, excess, raw, shr, unit3};
use crate::scalar::narrow;
use crate::trig::atan2_raw;
use crate::{Angle, Fixed, Vec2, Vec3, Wide};

/// The raw patterns of a 2D vector, lifted with a zero third coordinate.
#[inline]
fn raw2(v: Vec2) -> [i128; 3] {
    [i128::from(v.x.to_bits()), i128::from(v.y.to_bits()), 0]
}

/// A vector scaled down, if need be, to components of at most `bits` bits.
/// Angles do not change under scaling, so each vector is scaled on its own.
#[inline]
fn fitted(v: [i128; 3], bits: u32) -> [i128; 3] {
    shr(v, excess(&[v], bits))
}

/// A vector scaled by a power of two so that its largest component has
/// exactly `bits` significant bits — down when it is longer, *up* when it is
/// shorter, which is exact. For quantities that only depend on direction.
fn filled(v: [i128; 3], bits: u32) -> [i128; 3] {
    let largest = v
        .iter()
        .map(|component| component.unsigned_abs())
        .max()
        .unwrap_or(0);
    if largest == 0 {
        return v;
    }
    let have = 128 - largest.leading_zeros();
    if have > bits {
        shr(v, have - bits)
    } else {
        v.map(|component| component << (bits - have))
    }
}

/// Components scaled to a length of at most `max` (which is shorter than
/// their own length): multiplied by `max` over the length rounded up, and
/// rounded toward zero, so the result cannot come out longer than `max`.
fn shortened<const N: usize>(components: [Fixed; N], max: Fixed) -> [Fixed; N] {
    let raw = components.map(|component| i128::from(component.to_bits()));
    let squared: u128 = raw
        .iter()
        .map(|component| component.unsigned_abs() * component.unsigned_abs())
        .sum();
    let floor = squared.isqrt();
    let ceiling = if floor * floor == squared {
        floor
    } else {
        floor + 1
    };
    let Ok(length) = i128::try_from(ceiling) else {
        return components;
    };
    if length == 0 {
        return components;
    }
    raw.map(|component| Fixed::from_bits(narrow(component * i128::from(max.to_bits()) / length)))
}

impl Vec2 {
    /// One in every component.
    pub const ONE: Self = Self::splat(Fixed::ONE);

    /// The same value in every component.
    #[must_use]
    #[inline]
    pub const fn splat(value: Fixed) -> Self {
        Self { x: value, y: value }
    }

    /// Componentwise product.
    #[must_use]
    #[inline]
    pub fn component_mul(self, other: Self) -> Self {
        Self::new(self.x * other.x, self.y * other.y)
    }

    /// Componentwise minimum.
    #[must_use]
    #[inline]
    pub const fn component_min(self, other: Self) -> Self {
        Self::new(self.x.min(other.x), self.y.min(other.y))
    }

    /// Componentwise maximum.
    #[must_use]
    #[inline]
    pub const fn component_max(self, other: Self) -> Self {
        Self::new(self.x.max(other.x), self.y.max(other.y))
    }

    /// Componentwise absolute value.
    #[must_use]
    #[inline]
    pub fn abs(self) -> Self {
        Self::new(self.x.abs(), self.y.abs())
    }

    /// The largest component.
    #[must_use]
    #[inline]
    pub const fn max_component(self) -> Fixed {
        self.x.max(self.y)
    }

    /// The smallest component.
    #[must_use]
    #[inline]
    pub const fn min_component(self) -> Fixed {
        self.x.min(self.y)
    }

    /// A unit vector in the same direction, or zero for the zero vector.
    #[must_use]
    #[inline]
    pub fn normalize_or_zero(self) -> Self {
        self.normalize().unwrap_or(Self::ZERO)
    }

    /// A unit vector in the same direction, or `fallback` for the zero vector.
    #[must_use]
    #[inline]
    pub fn normalize_or(self, fallback: Self) -> Self {
        self.normalize().unwrap_or(fallback)
    }

    /// The unit direction together with the length it was divided by, or
    /// `None` for the zero vector.
    #[must_use]
    pub fn normalize_and_length(self) -> Option<(Self, Fixed)> {
        let unit = self.normalize()?;
        Some((unit, self.length()))
    }

    /// `self` with its component along a unit vector removed: the part
    /// perpendicular to `unit`. The same operation as [`Vec2::slide_along`].
    #[must_use]
    #[inline]
    pub fn reject_from_unit(self, unit: Self) -> Self {
        self - self.project_onto_unit(unit)
    }

    /// Shortened to at most `max` long, direction kept. A vector already
    /// within the limit is returned untouched; a negative limit is zero.
    ///
    /// The result is never longer than `max`: each component is scaled by
    /// `max` over the length rounded up, toward zero.
    #[must_use]
    pub fn clamp_length(self, max: Fixed) -> Self {
        let max = max.max(Fixed::ZERO);
        if self.length_squared_wide() <= max.wide_mul(max) {
            return self;
        }
        let [x, y] = shortened([self.x, self.y], max);
        Self::new(x, y)
    }

    /// Moved towards `target` by at most `max_distance`, never overshooting.
    #[must_use]
    pub fn move_towards(self, target: Self, max_distance: Fixed) -> Self {
        let delta = target - self;
        let clamped = delta.clamp_length(max_distance);
        if clamped == delta {
            target
        } else {
            self + clamped
        }
    }

    /// Reflected off a surface with unit `normal`: `v − 2(v·n)n`.
    #[must_use]
    #[inline]
    pub fn reflect(self, normal: Self) -> Self {
        self - normal * (Fixed::TWO * self.dot(normal))
    }

    /// The angle of this vector, counter-clockwise from +x. Zero for the
    /// zero vector.
    #[must_use]
    pub fn angle(self) -> crate::Angle {
        crate::Angle::atan2(self.y, self.x)
    }

    /// The unit vector at `angle`, counter-clockwise from +x.
    #[must_use]
    pub fn from_angle(angle: crate::Angle) -> Self {
        let (sin, cos) = angle.sin_cos();
        Self::new(cos, sin)
    }
}

impl Vec3 {
    /// One unit along x.
    pub const X: Self = Self::new(Fixed::ONE, Fixed::ZERO, Fixed::ZERO);
    /// One unit along y (up).
    pub const Y: Self = Self::new(Fixed::ZERO, Fixed::ONE, Fixed::ZERO);
    /// One unit along z (forward).
    pub const Z: Self = Self::new(Fixed::ZERO, Fixed::ZERO, Fixed::ONE);
    /// One in every component.
    pub const ONE: Self = Self::splat(Fixed::ONE);

    /// The same value in every component.
    #[must_use]
    #[inline]
    pub const fn splat(value: Fixed) -> Self {
        Self {
            x: value,
            y: value,
            z: value,
        }
    }

    /// Componentwise product.
    #[must_use]
    #[inline]
    pub fn component_mul(self, other: Self) -> Self {
        Self::new(self.x * other.x, self.y * other.y, self.z * other.z)
    }

    /// Componentwise minimum.
    #[must_use]
    #[inline]
    pub const fn component_min(self, other: Self) -> Self {
        Self::new(
            self.x.min(other.x),
            self.y.min(other.y),
            self.z.min(other.z),
        )
    }

    /// Componentwise maximum.
    #[must_use]
    #[inline]
    pub const fn component_max(self, other: Self) -> Self {
        Self::new(
            self.x.max(other.x),
            self.y.max(other.y),
            self.z.max(other.z),
        )
    }

    /// Componentwise absolute value.
    #[must_use]
    #[inline]
    pub fn abs(self) -> Self {
        Self::new(self.x.abs(), self.y.abs(), self.z.abs())
    }

    /// The largest component.
    #[must_use]
    #[inline]
    pub const fn max_component(self) -> Fixed {
        self.x.max(self.y).max(self.z)
    }

    /// The smallest component.
    #[must_use]
    #[inline]
    pub const fn min_component(self) -> Fixed {
        self.x.min(self.y).min(self.z)
    }

    /// A unit vector in the same direction, or zero for the zero vector.
    #[must_use]
    #[inline]
    pub fn normalize_or_zero(self) -> Self {
        self.normalize().unwrap_or(Self::ZERO)
    }

    /// A unit vector in the same direction, or `fallback` for the zero vector.
    #[must_use]
    #[inline]
    pub fn normalize_or(self, fallback: Self) -> Self {
        self.normalize().unwrap_or(fallback)
    }

    /// The unit direction together with the length it was divided by, or
    /// `None` for the zero vector.
    #[must_use]
    pub fn normalize_and_length(self) -> Option<(Self, Fixed)> {
        let unit = self.normalize()?;
        Some((unit, self.length()))
    }

    /// The component of `self` along a unit vector.
    #[must_use]
    #[inline]
    pub fn project_onto_unit(self, unit: Self) -> Self {
        unit * self.dot(unit)
    }

    /// `self` with its component along a unit vector removed: the part
    /// perpendicular to `unit`. The same operation as [`Vec3::slide_along`].
    #[must_use]
    #[inline]
    pub fn reject_from_unit(self, unit: Self) -> Self {
        self - self.project_onto_unit(unit)
    }

    /// Two unit vectors `(a, b)` perpendicular to `self` and to each other,
    /// with `a × b == self` — a right-handed frame whose third axis is `self`.
    ///
    /// `self` must be unit-length. The choice is a pure function of the
    /// components (the world axis `self` leans on least is crossed in), so it
    /// is the same on every machine but is not continuous across directions.
    /// The zero vector answers `(X, Y)`.
    #[must_use]
    pub fn any_orthonormal_pair(self) -> (Self, Self) {
        let (ax, ay, az) = (
            self.x.to_bits().unsigned_abs(),
            self.y.to_bits().unsigned_abs(),
            self.z.to_bits().unsigned_abs(),
        );
        let reference = if ax <= ay && ax <= az {
            Self::X
        } else if ay <= az {
            Self::Y
        } else {
            Self::Z
        };
        let Some(first) = self.cross(reference).normalize() else {
            return (Self::X, Self::Y);
        };
        // `self × first` is unit already when `self` is; normalising again
        // removes the rounding of the cross product.
        let second = self.cross(first).normalize_or(Self::Y);
        (first, second)
    }

    /// Shortened to at most `max` long, direction kept. A vector already
    /// within the limit is returned untouched; a negative limit is zero.
    ///
    /// The result is never longer than `max`: each component is scaled by
    /// `max` over the length rounded up, toward zero.
    #[must_use]
    pub fn clamp_length(self, max: Fixed) -> Self {
        let max = max.max(Fixed::ZERO);
        if self.length_squared_wide() <= max.wide_mul(max) {
            return self;
        }
        let [x, y, z] = shortened([self.x, self.y, self.z], max);
        Self::new(x, y, z)
    }

    /// Moved towards `target` by at most `max_distance`, never overshooting.
    #[must_use]
    pub fn move_towards(self, target: Self, max_distance: Fixed) -> Self {
        let delta = target - self;
        let clamped = delta.clamp_length(max_distance);
        if clamped == delta {
            target
        } else {
            self + clamped
        }
    }

    /// Reflected off a surface with unit `normal`: `v − 2(v·n)n`.
    #[must_use]
    #[inline]
    pub fn reflect(self, normal: Self) -> Self {
        self - normal * (Fixed::TWO * self.dot(normal))
    }

    /// The dot product at full width: exact, and unable to overflow at any
    /// scale a world reaches. The form to compare with.
    #[must_use]
    #[inline]
    pub fn dot_wide(self, other: Self) -> crate::Wide {
        self.x.wide_mul(other.x) + self.y.wide_mul(other.y) + self.z.wide_mul(other.z)
    }

    /// The dot product with the three products summed at full width and
    /// rounded once: within half a raw unit of the exact value, where
    /// [`Vec3::dot`] rounds each product and can be a unit and a half out.
    /// The one to use in new code; `dot` keeps the bits existing code
    /// reproduces against.
    #[inline]
    #[must_use]
    pub fn dot_fused(self, other: Self) -> Fixed {
        Fixed::sum_of_products([(self.x, other.x), (self.y, other.y), (self.z, other.z)])
    }

    /// The cross product with each component's two products subtracted at
    /// full width and rounded once. See [`Vec3::dot_fused`].
    #[inline]
    #[must_use]
    pub fn cross_fused(self, other: Self) -> Self {
        Self::new(
            Fixed::sum_of_products([(self.y, other.z), (-self.z, other.y)]),
            Fixed::sum_of_products([(self.z, other.x), (-self.x, other.z)]),
            Fixed::sum_of_products([(self.x, other.y), (-self.y, other.x)]),
        )
    }

    /// The horizontal part: `(x, z)` as a [`Vec2`], dropping height.
    #[must_use]
    #[inline]
    pub const fn xz(self) -> Vec2 {
        Vec2::new(self.x, self.z)
    }

    /// The `(x, y)` part as a [`Vec2`].
    #[must_use]
    #[inline]
    pub const fn xy(self) -> Vec2 {
        Vec2::new(self.x, self.y)
    }
}

impl Vec3 {
    /// The unit vector along `self`, each component rounded to nearest, or
    /// `None` for the zero vector.
    ///
    /// Tighter and cheaper than [`Vec3::normalize`]: the vector is scaled to
    /// thirty significant bits first, so the result is within half a raw
    /// unit per component of the true direction at any magnitude, and the
    /// whole computation stays in 64-bit arithmetic. The two differ in the
    /// last place; `normalize` keeps its bits for the code already written
    /// against it.
    #[must_use]
    #[inline]
    pub fn unit(self) -> Option<Self> {
        unit3(raw(self))
    }

    /// [`Vec3::unit`], or `fallback` for the zero vector.
    #[must_use]
    #[inline]
    pub fn unit_or(self, fallback: Self) -> Self {
        self.unit().unwrap_or(fallback)
    }

    /// [`Vec3::unit`] together with the length, or `None` for the zero
    /// vector.
    #[must_use]
    pub fn unit_and_length(self) -> Option<(Self, Fixed)> {
        Some((self.unit()?, self.length()))
    }

    /// The unit vector along `self × other`, or `None` when the two are
    /// parallel or either is zero.
    ///
    /// The cross product is taken exactly before it is normalised, so two
    /// short or nearly parallel vectors still give a normal good to the last
    /// place — where normalising the rounded [`Vec3::cross`] would be
    /// normalising noise.
    #[must_use]
    pub fn cross_unit(self, other: Self) -> Option<Self> {
        unit3(cross(fitted(raw(self), 62), fitted(raw(other), 62)))
    }

    /// The angle between two vectors, in `[0, ½]` of a turn. Neither has to
    /// be unit length. Zero if either is the zero vector.
    ///
    /// `atan2(|a × b|, a · b)` on exact products: well conditioned at every
    /// angle, where the arccosine of a normalised dot product loses half its
    /// digits near zero and near a half turn.
    #[must_use]
    pub fn angle_between(self, other: Self) -> Angle {
        // Each scaled on its own to thirty bits, up as well as down: the
        // angle does not depend on either length, and a short vector's
        // cross product would otherwise floor to a coarse magnitude.
        let (a, b) = (filled(raw(self), 30), filled(raw(other), 30));
        let across = cross(a, b);
        let magnitude = across
            .iter()
            .map(|component| component.unsigned_abs() * component.unsigned_abs())
            .sum::<u128>()
            .isqrt();
        atan2_raw(i128::try_from(magnitude).unwrap_or(i128::MAX), dot(a, b))
    }

    /// The angle from `self` to `other` measured about `axis` by the
    /// right-hand rule, in `(−½, ½]` of a turn as a wrapping [`Angle`]. The
    /// two vectors are taken as they project onto the plane the axis is
    /// normal to.
    #[must_use]
    pub fn signed_angle_about(self, other: Self, axis: Self) -> Angle {
        // Twenty-six-bit vectors keep the triple products of the projection
        // inside the word (the sine side below 2¹²⁵, the cosine side below
        // 2¹²⁵ after its shift). Each is scaled on its own, up as well as
        // down, since the angle depends on none of the lengths.
        let (a, b, n) = (
            filled(raw(self), 26),
            filled(raw(other), 26),
            filled(raw(axis), 26),
        );
        let axis_squared = dot(n, n);
        if axis_squared == 0 {
            return Angle::ZERO;
        }
        // With L = |axis|: n·(a × b) = L·|a'||b'|·sin θ, and
        // (a·b)·L² − (a·n)(b·n) = L²·|a'||b'|·cos θ, where a' and b' are the
        // projections. The sine's side is one factor of L short, so it is
        // multiplied by L — taken with sixteen extra bits so the root's
        // flooring is far below the result's last place.
        let sine = dot(n, cross(a, b));
        let cosine = dot(a, b) * axis_squared - dot(a, n) * dot(b, n);
        let length =
            i128::try_from((axis_squared.unsigned_abs() << 32).isqrt()).unwrap_or(i128::MAX);
        atan2_raw(sine * length, cosine << 16)
    }
}

impl Vec2 {
    /// The dot product at full width: exact, and unable to overflow at any
    /// scale a world reaches.
    #[must_use]
    #[inline]
    pub fn dot_wide(self, other: Self) -> crate::Wide {
        self.x.wide_mul(other.x) + self.y.wide_mul(other.y)
    }

    /// The dot product with both products summed at full width and rounded
    /// once. See [`Vec3::dot_fused`].
    #[inline]
    #[must_use]
    pub fn dot_fused(self, other: Self) -> Fixed {
        Fixed::sum_of_products([(self.x, other.x), (self.y, other.y)])
    }

    /// The 2D cross product at full width: exact, so its sign is the true
    /// side `other` lies on.
    #[must_use]
    #[inline]
    pub fn cross_wide(self, other: Self) -> Wide {
        self.x.wide_mul(other.y) - self.y.wide_mul(other.x)
    }

    /// The unit vector along `self`, each component rounded to nearest, or
    /// `None` for the zero vector. See [`Vec3::unit`].
    #[must_use]
    #[inline]
    pub fn unit(self) -> Option<Self> {
        let unit = unit3(raw2(self))?;
        Some(Self::new(unit.x, unit.y))
    }

    /// [`Vec2::unit`], or `fallback` for the zero vector.
    #[must_use]
    #[inline]
    pub fn unit_or(self, fallback: Self) -> Self {
        self.unit().unwrap_or(fallback)
    }

    /// [`Vec2::unit`] together with the length, or `None` for the zero
    /// vector.
    #[must_use]
    pub fn unit_and_length(self) -> Option<(Self, Fixed)> {
        Some((self.unit()?, self.length()))
    }

    /// The angle from `self` to `other`, counter-clockwise positive, in
    /// `(−½, ½]` of a turn as a wrapping [`Angle`]. Neither has to be unit
    /// length; zero if either is the zero vector.
    #[must_use]
    pub fn signed_angle_to(self, other: Self) -> Angle {
        let (a, b) = (fitted(raw2(self), 62), fitted(raw2(other), 62));
        atan2_raw(a[0] * b[1] - a[1] * b[0], a[0] * b[0] + a[1] * b[1])
    }

    /// With a third coordinate appended: `(x, y, z)`.
    #[must_use]
    #[inline]
    pub const fn extend(self, z: Fixed) -> Vec3 {
        Vec3::new(self.x, self.y, z)
    }

    /// Lifted onto the ground plane: `(x, height, y)`.
    #[must_use]
    #[inline]
    pub const fn to_xz(self, height: Fixed) -> Vec3 {
        Vec3::new(self.x, height, self.y)
    }
}

impl Div<Fixed> for Vec2 {
    type Output = Self;
    /// Componentwise; a zero divisor panics like [`Fixed`] division.
    #[inline]
    fn div(self, divisor: Fixed) -> Self {
        Self::new(self.x / divisor, self.y / divisor)
    }
}

impl Div<Fixed> for Vec3 {
    type Output = Self;
    /// Componentwise; a zero divisor panics like [`Fixed`] division.
    #[inline]
    fn div(self, divisor: Fixed) -> Self {
        Self::new(self.x / divisor, self.y / divisor, self.z / divisor)
    }
}

impl AddAssign for Vec2 {
    #[inline]
    fn add_assign(&mut self, other: Self) {
        *self = *self + other;
    }
}

impl SubAssign for Vec2 {
    #[inline]
    fn sub_assign(&mut self, other: Self) {
        *self = *self - other;
    }
}

impl MulAssign<Fixed> for Vec2 {
    #[inline]
    fn mul_assign(&mut self, factor: Fixed) {
        *self = *self * factor;
    }
}

impl DivAssign<Fixed> for Vec2 {
    #[inline]
    fn div_assign(&mut self, divisor: Fixed) {
        *self = *self / divisor;
    }
}

impl AddAssign for Vec3 {
    #[inline]
    fn add_assign(&mut self, other: Self) {
        *self = *self + other;
    }
}

impl SubAssign for Vec3 {
    #[inline]
    fn sub_assign(&mut self, other: Self) {
        *self = *self - other;
    }
}

impl MulAssign<Fixed> for Vec3 {
    #[inline]
    fn mul_assign(&mut self, factor: Fixed) {
        *self = *self * factor;
    }
}

impl DivAssign<Fixed> for Vec3 {
    #[inline]
    fn div_assign(&mut self, divisor: Fixed) {
        *self = *self / divisor;
    }
}

impl core::iter::Sum for Vec2 {
    #[inline]
    fn sum<I: Iterator<Item = Self>>(iter: I) -> Self {
        iter.fold(Self::ZERO, |total, value| total + value)
    }
}

impl core::iter::Sum for Vec3 {
    #[inline]
    fn sum<I: Iterator<Item = Self>>(iter: I) -> Self {
        iter.fold(Self::ZERO, |total, value| total + value)
    }
}

#[cfg(test)]
mod tests {
    use super::shortened;
    use crate::Fixed;

    /// A zero vector has no direction to keep: it is returned as it is,
    /// without dividing by its zero length.
    #[test]
    fn shortening_nothing_is_nothing() {
        assert_eq!(shortened([Fixed::ZERO; 3], Fixed::ONE), [Fixed::ZERO; 3]);
        // And a 3-4-5 vector to length one is (0.6, 0.8), rounded toward zero.
        let [x, y] = shortened([Fixed::from_int(3), Fixed::from_int(4)], Fixed::ONE);
        assert_eq!((x.to_bits(), y.to_bits()), (39_321, 52_428));
    }
}
