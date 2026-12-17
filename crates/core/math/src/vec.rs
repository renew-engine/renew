//! Vector value types. Layout: tightly packed `f32` fields in declaration
//! order (`#[repr(C)]`); `Vec4` is additionally 16-byte aligned.

use core::ops::{
    Add, AddAssign, Div, DivAssign, Index, IndexMut, Mul, MulAssign, Neg, Sub, SubAssign,
};

/// A 2-component `f32` vector. Layout: `[x, y]`, 8 bytes, align 4.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec2 {
    /// The X component.
    pub x: f32,
    /// The Y component.
    pub y: f32,
}

/// A 3-component `f32` vector. Layout: `[x, y, z]`, 12 bytes, align 4.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec3 {
    /// The X component.
    pub x: f32,
    /// The Y component.
    pub y: f32,
    /// The Z component.
    pub z: f32,
}

/// A 4-component `f32` vector. Layout: `[x, y, z, w]`, 16 bytes,
/// align 16 (SIMD-ready).
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec4 {
    /// The X component.
    pub x: f32,
    /// The Y component.
    pub y: f32,
    /// The Z component.
    pub z: f32,
    /// The W component.
    pub w: f32,
}

/// Implements the shared surface for a vector type; per-component
/// operations are arithmetic on every path (no branches).
macro_rules! vector_common {
    ($name:ident, $count:literal, $($component:ident),+) => {
        impl $name {
            /// Every component zero.
            pub const ZERO: Self = Self { $($component: 0.0),+ };

            /// Every component one.
            pub const ONE: Self = Self { $($component: 1.0),+ };

            /// Build from an array in component order.
            #[must_use]
            pub const fn from_array(array: [f32; $count]) -> Self {
                let [$($component),+] = array;
                Self { $($component),+ }
            }

            /// The components as an array, in order.
            #[must_use]
            pub const fn to_array(self) -> [f32; $count] {
                [$(self.$component),+]
            }

            /// Component-wise absolute value.
            #[must_use]
            pub fn abs(self) -> Self {
                Self { $($component: self.$component.abs()),+ }
            }

            /// Component-wise sign: `1.0`, `-1.0`, or NaN for NaN (see
            /// [`f32::signum`]).
            #[must_use]
            pub fn signum(self) -> Self {
                Self { $($component: self.$component.signum()),+ }
            }

            /// Component-wise floor.
            #[must_use]
            pub fn floor(self) -> Self {
                Self { $($component: self.$component.floor()),+ }
            }

            /// Component-wise ceiling.
            #[must_use]
            pub fn ceil(self) -> Self {
                Self { $($component: self.$component.ceil()),+ }
            }

            /// Component-wise round to nearest, ties away from zero.
            #[must_use]
            pub fn round(self) -> Self {
                Self { $($component: self.$component.round()),+ }
            }

            /// Component-wise fractional part, `self - self.floor()`,
            /// in `[0, 1)` — strictly below one: a tiny negative
            /// component whose fraction rounds up to one gives zero, the
            /// start of the next unit.
            #[must_use]
            pub fn fract(self) -> Self {
                let part = |v: f32| {
                    let f = v - v.floor();
                    if f >= 1.0 { 0.0 } else { f }
                };
                Self { $($component: part(self.$component)),+ }
            }

            /// Component-wise product (the same as `self * other`).
            #[must_use]
            pub fn component_mul(self, other: Self) -> Self {
                Self { $($component: self.$component * other.$component),+ }
            }

            /// Component-wise quotient (the same as `self / other`).
            #[must_use]
            pub fn component_div(self, other: Self) -> Self {
                Self { $($component: self.$component / other.$component),+ }
            }

            /// The smallest component.
            #[must_use]
            pub fn min_element(self) -> f32 {
                f32::INFINITY $(.min(self.$component))+
            }

            /// The largest component.
            #[must_use]
            pub fn max_element(self) -> f32 {
                f32::NEG_INFINITY $(.max(self.$component))+
            }

            /// Whether every component is finite (neither infinite nor
            /// NaN).
            #[must_use]
            pub fn is_finite(self) -> bool {
                true $(& self.$component.is_finite())+
            }

            /// Distance between two points.
            #[must_use]
            pub fn distance(self, other: Self) -> f32 {
                (other - self).length()
            }

            /// Squared distance between two points.
            #[must_use]
            pub fn distance_squared(self, other: Self) -> f32 {
                (other - self).length_squared()
            }

            /// Unit vector in this vector's direction, or `fallback` when
            /// [`normalize`](Self::normalize) would answer zero.
            #[must_use]
            pub fn normalize_or(self, fallback: Self) -> Self {
                self.unit().unwrap_or(fallback)
            }

            /// The unit vector by the single division when the squared
            /// length is a normal float, and by the rescaling path of
            /// [`try_normalize`](Self::try_normalize) when it under- or
            /// overflows.
            fn unit(self) -> Option<Self> {
                let length_squared = self.length_squared();
                if length_squared.is_normal() {
                    Some(self / length_squared.sqrt())
                } else {
                    self.try_normalize()
                }
            }

            /// The same as [`normalize`](Self::normalize); spelled out for
            /// call sites that want the zero fallback visible.
            #[must_use]
            pub fn normalize_or_zero(self) -> Self {
                self.normalize()
            }

            /// Whether the length is one to within `1e-4` (squared).
            #[must_use]
            pub fn is_normalized(self) -> bool {
                (self.length_squared() - 1.0).abs() <= 2e-4
            }

            /// This vector with its length limited to `max_length`
            /// (direction kept). A negative or NaN `max_length` is zero.
            #[must_use]
            pub fn clamp_length_max(self, max_length: f32) -> Self {
                let max_length = max_length.max(0.0);
                let length_squared = self.length_squared();
                if length_squared > max_length * max_length {
                    let length = length_squared.sqrt();
                    if length.is_finite() {
                        self * (max_length / length)
                    } else {
                        // The squared length overflowed: scale the
                        // direction, found without squaring.
                        self.try_normalize().map_or(Self::ZERO, |unit| unit * max_length)
                    }
                } else {
                    self
                }
            }

            /// Step from `self` toward `target` by at most `max_delta`
            /// (a distance), never overshooting. A negative or NaN
            /// `max_delta` does not move.
            #[must_use]
            pub fn move_towards(self, target: Self, max_delta: f32) -> Self {
                let max_delta = max_delta.max(0.0);
                let offset = target - self;
                let distance = offset.length();
                if distance <= max_delta || distance <= 0.0 {
                    target
                } else {
                    self + offset * (max_delta / distance)
                }
            }

            /// Frame-rate independent exponential approach to `target`:
            /// `lambda` is the decay rate per second, `dt` the elapsed
            /// seconds (see [`crate::damp`], whose answers it shares
            /// component by component: an infinite rate lands exactly on
            /// `target`, whatever the magnitudes).
            #[must_use]
            pub fn damp(self, target: Self, lambda: f32, dt: f32) -> Self {
                if !(lambda > 0.0 && dt > 0.0) {
                    return self;
                }
                let k = 1.0 - (-lambda * dt).exp();
                // Measured from the nearer end, as the scalar `lerp` is,
                // so the rounding of `target - self` shrinks with the
                // remaining gap.
                if k < 0.5 {
                    self + (target - self) * k
                } else {
                    target - (target - self) * (1.0 - k)
                }
            }

            /// Critically damped approach to `target` — the vector form
            /// of [`crate::smooth_damp`], with `max_speed` limiting the
            /// speed along the straight line to the target. Returns the
            /// new value and the new velocity; feed the velocity back in
            /// on the next call.
            #[must_use]
            pub fn smooth_damp(
                self,
                target: Self,
                velocity: Self,
                smooth_time: f32,
                max_speed: f32,
                dt: f32,
            ) -> (Self, Self) {
                let elapsed = dt > 0.0;
                if !elapsed {
                    return (self, velocity);
                }
                let smooth_time = smooth_time.max(1e-4);
                let omega = 2.0 / smooth_time;
                let x = omega * dt;
                let decay = 1.0 / (1.0 + x + 0.48 * x * x + 0.235 * x * x * x);
                let change = (self - target).clamp_length_max(max_speed.max(0.0) * smooth_time);
                let goal = self - change;
                let temp = (velocity + change * omega) * dt;
                let new_velocity = (velocity - temp * omega) * decay;
                let output = goal + (change + temp) * decay;
                // Past the target along the line it was approached on:
                // land on it and stop.
                if (target - self).dot(output - target) > 0.0 {
                    (target, Self::ZERO)
                } else {
                    (output, new_velocity)
                }
            }

            /// A vector from its components.
            #[must_use]
            pub const fn new($($component: f32),+) -> Self {
                Self { $($component),+ }
            }

            /// A vector with every component equal to `value`.
            #[must_use]
            pub const fn splat(value: f32) -> Self {
                Self { $($component: value),+ }
            }

            /// Component-wise minimum (branchless).
            #[must_use]
            pub fn min(self, other: Self) -> Self {
                Self { $($component: self.$component.min(other.$component)),+ }
            }

            /// Component-wise maximum (branchless).
            #[must_use]
            pub fn max(self, other: Self) -> Self {
                Self { $($component: self.$component.max(other.$component)),+ }
            }

            /// Component-wise clamp (branchless). Caller contract: each
            /// `low` component does not exceed its `high` counterpart.
            #[must_use]
            pub fn clamp(self, low: Self, high: Self) -> Self {
                self.max(low).min(high)
            }

            /// Linear interpolation. For finite inputs whose difference
            /// does not overflow, `t = 0` yields `self` exactly (signed
            /// zero excepted: `-0.0` components come back as `+0.0`).
            ///
            /// `t = 1` yields `other` only to the rounding of
            /// `other - self`: exact for components of similar size, but
            /// `splat(1e8).lerp(ONE, 1.0)` is zero. Where landing on the
            /// end matters, use the scalar [`crate::lerp`] per component
            /// (measured from the nearer end) or [`damp`](Self::damp).
            #[must_use]
            pub fn lerp(self, other: Self, t: f32) -> Self {
                self + (other - self) * t
            }

            /// Dot product: the sum of the component products.
            #[must_use]
            pub fn dot(self, other: Self) -> f32 {
                0.0 $(+ self.$component * other.$component)+
            }

            /// The squared length — cheaper than [`length`](Self::length)
            /// when only comparing.
            #[must_use]
            pub fn length_squared(self) -> f32 {
                self.dot(self)
            }

            /// The Euclidean length.
            #[must_use]
            pub fn length(self) -> f32 {
                self.length_squared().sqrt()
            }

            /// Unit vector in this vector's direction; a vector with no
            /// usable direction answers [`ZERO`](Self::ZERO).
            ///
            /// "No usable direction" is a zero vector or one with a
            /// non-finite component. Whenever the squared length is a
            /// normal float this is the single division
            /// `self / self.length()`, bit for bit; when it under- or
            /// overflows (components beyond about `1.8e19` or below
            /// about `1e-19`) the components are rescaled first, as in
            /// [`try_normalize`](Self::try_normalize), so very long and
            /// very short vectors still give a unit answer.
            /// `try_normalize` reports the degenerate case instead.
            #[must_use]
            pub fn normalize(self) -> Self {
                self.unit().unwrap_or(Self::ZERO)
            }

            /// Unit vector, or `None` for vectors without a usable
            /// direction (zero, or containing non-finite components).
            /// Robust across the full finite range: components are
            /// pre-scaled by the largest magnitude, so subnormal and
            /// near-overflow vectors normalize accurately instead of
            /// degrading through squared-length rounding.
            #[must_use]
            pub fn try_normalize(self) -> Option<Self> {
                // `f32::max` ignores NaN, so the magnitude alone cannot
                // prove the input clean — the scaled length is guarded
                // too, and NaN poisons it by construction.
                let magnitude = 0.0_f32 $(.max(self.$component.abs()))+;
                if !(magnitude > 0.0 && magnitude.is_finite()) {
                    return None;
                }
                let scaled = self / magnitude;
                let length = scaled.length();
                if length > 0.0 && length.is_finite() {
                    Some(scaled / length)
                } else {
                    None
                }
            }
        }

        impl Add for $name {
            type Output = Self;
            fn add(self, other: Self) -> Self {
                Self { $($component: self.$component + other.$component),+ }
            }
        }

        impl Sub for $name {
            type Output = Self;
            fn sub(self, other: Self) -> Self {
                Self { $($component: self.$component - other.$component),+ }
            }
        }

        impl Neg for $name {
            type Output = Self;
            fn neg(self) -> Self {
                Self { $($component: -self.$component),+ }
            }
        }

        impl Mul<f32> for $name {
            type Output = Self;
            fn mul(self, scalar: f32) -> Self {
                Self { $($component: self.$component * scalar),+ }
            }
        }

        impl Div<f32> for $name {
            type Output = Self;
            fn div(self, scalar: f32) -> Self {
                Self { $($component: self.$component / scalar),+ }
            }
        }

        impl Mul for $name {
            type Output = Self;
            /// Component-wise product.
            fn mul(self, other: Self) -> Self {
                Self { $($component: self.$component * other.$component),+ }
            }
        }

        impl Div for $name {
            type Output = Self;
            /// Component-wise quotient.
            fn div(self, other: Self) -> Self {
                Self { $($component: self.$component / other.$component),+ }
            }
        }

        impl Mul<$name> for f32 {
            type Output = $name;
            fn mul(self, vector: $name) -> $name {
                $name { $($component: self * vector.$component),+ }
            }
        }

        impl AddAssign for $name {
            fn add_assign(&mut self, other: Self) {
                $(self.$component += other.$component;)+
            }
        }

        impl SubAssign for $name {
            fn sub_assign(&mut self, other: Self) {
                $(self.$component -= other.$component;)+
            }
        }

        impl MulAssign<f32> for $name {
            fn mul_assign(&mut self, scalar: f32) {
                $(self.$component *= scalar;)+
            }
        }

        impl DivAssign<f32> for $name {
            fn div_assign(&mut self, scalar: f32) {
                $(self.$component /= scalar;)+
            }
        }

        impl MulAssign for $name {
            fn mul_assign(&mut self, other: Self) {
                $(self.$component *= other.$component;)+
            }
        }

        impl DivAssign for $name {
            fn div_assign(&mut self, other: Self) {
                $(self.$component /= other.$component;)+
            }
        }

        impl From<[f32; $count]> for $name {
            fn from(array: [f32; $count]) -> Self {
                Self::from_array(array)
            }
        }

        impl From<$name> for [f32; $count] {
            fn from(vector: $name) -> Self {
                vector.to_array()
            }
        }

        impl core::iter::Sum for $name {
            fn sum<I: Iterator<Item = Self>>(iter: I) -> Self {
                iter.fold(Self::ZERO, |total, vector| total + vector)
            }
        }
    };
}

vector_common!(Vec2, 2, x, y);
vector_common!(Vec3, 3, x, y, z);
vector_common!(Vec4, 4, x, y, z, w);

// Layout is API (see the type docs); hold it at compile time.
const _: () = {
    assert!(core::mem::size_of::<Vec2>() == 8 && core::mem::align_of::<Vec2>() == 4);
    assert!(core::mem::size_of::<Vec3>() == 12 && core::mem::align_of::<Vec3>() == 4);
    assert!(core::mem::size_of::<Vec4>() == 16 && core::mem::align_of::<Vec4>() == 16);
};

impl Vec2 {
    /// The unit vector along +X.
    pub const X: Self = Self::new(1.0, 0.0);
    /// The unit vector along +Y.
    pub const Y: Self = Self::new(0.0, 1.0);

    /// The unit vector at `radians` from +X, turning toward +Y.
    #[must_use]
    pub fn from_angle(radians: f32) -> Self {
        let (sin, cos) = radians.sin_cos();
        Self::new(cos, sin)
    }

    /// The angle of this vector from +X, turning toward +Y, in
    /// `(-PI, PI]` radians. The zero vector answers zero.
    #[must_use]
    pub fn angle(self) -> f32 {
        self.y.atan2(self.x)
    }

    /// This vector turned a quarter turn from +X toward +Y:
    /// `(-y, x)`.
    #[must_use]
    pub const fn perp(self) -> Self {
        Self::new(-self.y, self.x)
    }

    /// The 2D cross product `self.x * other.y - self.y * other.x`:
    /// positive when `other` lies on the +X-toward-+Y side of `self`.
    #[must_use]
    pub fn perp_dot(self, other: Self) -> f32 {
        self.x * other.y - self.y * other.x
    }

    /// This vector rotated by `radians`, turning +X toward +Y.
    #[must_use]
    pub fn rotate(self, radians: f32) -> Self {
        let (sin, cos) = radians.sin_cos();
        Self::new(self.x * cos - self.y * sin, self.x * sin + self.y * cos)
    }

    /// The signed angle from `self` to `other`, in `(-PI, PI]` radians,
    /// positive turning +X toward +Y. Lengths do not matter.
    #[must_use]
    pub fn angle_to(self, other: Self) -> f32 {
        self.perp_dot(other).atan2(self.dot(other))
    }

    /// This vector mirrored about a surface with unit `normal`.
    #[must_use]
    pub fn reflect(self, normal: Self) -> Self {
        self - normal * (2.0 * self.dot(normal))
    }

    /// The part of this vector along `other`; zero when `other` has no
    /// direction.
    #[must_use]
    pub fn project_onto(self, other: Self) -> Self {
        let length_squared = other.length_squared();
        if length_squared > 0.0 {
            other * (self.dot(other) / length_squared)
        } else {
            Self::ZERO
        }
    }

    /// Extend with a `z` component.
    #[must_use]
    pub const fn extend(self, z: f32) -> Vec3 {
        Vec3::new(self.x, self.y, z)
    }
}

impl Vec3 {
    /// The unit vector along +X.
    pub const X: Self = Self::new(1.0, 0.0, 0.0);
    /// The unit vector along +Y (world up).
    pub const Y: Self = Self::new(0.0, 1.0, 0.0);
    /// The unit vector along +Z (an object's forward).
    pub const Z: Self = Self::new(0.0, 0.0, 1.0);

    /// Cross product (right-handed).
    #[must_use]
    pub fn cross(self, other: Self) -> Self {
        Self {
            x: self.y * other.z - self.z * other.y,
            y: self.z * other.x - self.x * other.z,
            z: self.x * other.y - self.y * other.x,
        }
    }

    /// Extend with a `w` component.
    #[must_use]
    pub const fn extend(self, w: f32) -> Vec4 {
        Vec4::new(self.x, self.y, self.z, w)
    }

    /// Drop the `z` component.
    #[must_use]
    pub const fn truncate(self) -> Vec2 {
        Vec2::new(self.x, self.y)
    }

    /// This vector mirrored about a surface with unit `normal`: the
    /// direction an incoming ray leaves in.
    #[must_use]
    pub fn reflect(self, normal: Self) -> Self {
        self - normal * (2.0 * self.dot(normal))
    }

    /// The direction an incoming unit vector takes through a surface
    /// with unit `normal`, for the ratio `eta` of the refractive index
    /// it leaves to the one it enters. `None` on total internal
    /// reflection.
    #[must_use]
    pub fn refract(self, normal: Self, eta: f32) -> Option<Self> {
        let cos_incident = self.dot(normal);
        let k = 1.0 - eta * eta * (1.0 - cos_incident * cos_incident);
        if k < 0.0 {
            None
        } else {
            Some(self * eta - normal * (eta * cos_incident + k.sqrt()))
        }
    }

    /// The part of this vector along `other`; zero when `other` has no
    /// direction.
    #[must_use]
    pub fn project_onto(self, other: Self) -> Self {
        let length_squared = other.length_squared();
        if length_squared > 0.0 {
            other * (self.dot(other) / length_squared)
        } else {
            Self::ZERO
        }
    }

    /// The part of this vector perpendicular to `other`:
    /// `self - self.project_onto(other)`.
    #[must_use]
    pub fn reject_from(self, other: Self) -> Self {
        self - self.project_onto(other)
    }

    /// This vector flattened onto the plane with unit `normal` (the
    /// same as [`reject_from`](Self::reject_from) for a unit vector):
    /// the direction of travel along a surface.
    #[must_use]
    pub fn project_on_plane(self, normal: Self) -> Self {
        self - normal * self.dot(normal)
    }

    /// Turn toward `target` by at most `max_radians` and change length
    /// toward its length by at most `max_length_delta`, never
    /// overshooting either. Vectors pointing exactly opposite turn about
    /// an arbitrary perpendicular axis.
    #[must_use]
    pub fn rotate_towards(self, target: Self, max_radians: f32, max_length_delta: f32) -> Self {
        let from_length = self.length();
        let to_length = target.length();
        let length = crate::move_towards(from_length, to_length, max_length_delta);
        if from_length <= 0.0 || to_length <= 0.0 {
            // Nothing to turn from, or nothing to turn to.
            return if to_length > 0.0 {
                target * (length / to_length)
            } else {
                self.normalize() * length
            };
        }
        let from = self / from_length;
        let to = target / to_length;
        let angle = from.angle_between(to);
        if angle <= max_radians {
            return to * length;
        }
        // The unit vector perpendicular to `from` in the plane of the
        // turn; any perpendicular when the two are opposite.
        let sideways = to
            .project_on_plane(from)
            .try_normalize()
            .unwrap_or_else(|| from.any_orthonormal_vector());
        let (sin, cos) = max_radians.sin_cos();
        (from * cos + sideways * sin) * length
    }

    /// Two unit vectors that, with this **unit** vector, form a
    /// right-handed orthonormal basis: `a.cross(b) == self`.
    ///
    /// Branch-free and continuous everywhere except the single
    /// direction `-Z` (the construction of Duff et al., "Building an
    /// Orthonormal Basis, Revisited").
    #[must_use]
    pub fn any_orthonormal_pair(self) -> (Self, Self) {
        let sign = 1.0_f32.copysign(self.z);
        let a = -1.0 / (sign + self.z);
        let b = self.x * self.y * a;
        (
            Self::new(1.0 + sign * self.x * self.x * a, sign * b, -sign * self.x),
            Self::new(b, sign + self.y * self.y * a, -self.y),
        )
    }

    /// Some unit vector perpendicular to this **unit** vector.
    #[must_use]
    pub fn any_orthonormal_vector(self) -> Self {
        self.any_orthonormal_pair().0
    }

    /// The unsigned angle between two vectors, in `[0, PI]` radians.
    /// Lengths do not matter; a zero vector answers zero. Computed from
    /// `atan2(|a x b|, a . b)`, which stays accurate near 0 and PI where
    /// the arc-cosine form loses half its digits.
    #[must_use]
    pub fn angle_between(self, other: Self) -> f32 {
        self.cross(other).length().atan2(self.dot(other))
    }

    /// The signed angle from `self` to `other` around `axis`, in
    /// `(-PI, PI]` radians: positive when the turn is counter-clockwise
    /// seen from the tip of `axis`.
    #[must_use]
    pub fn signed_angle(self, other: Self, axis: Self) -> f32 {
        let cross = self.cross(other);
        cross
            .length()
            .copysign(cross.dot(axis))
            .atan2(self.dot(other))
    }

    /// Spherical interpolation between two directions: the direction
    /// turns at a constant rate and the length interpolates linearly.
    /// Falls back to a plain lerp when either end has no direction or
    /// the two are opposite (no unique arc).
    #[must_use]
    pub fn slerp(self, other: Self, t: f32) -> Self {
        let from_length = self.length();
        let to_length = other.length();
        if from_length <= 0.0 || to_length <= 0.0 {
            return self.lerp(other, t);
        }
        let from = self / from_length;
        let to = other / to_length;
        let angle = from.angle_between(to);
        let sin = angle.sin();
        if sin.abs() < 1e-6 {
            return self.lerp(other, t);
        }
        let direction = (from * ((1.0 - t) * angle).sin() + to * (t * angle).sin()) / sin;
        direction * (from_length + (to_length - from_length) * t)
    }

    /// The `x` and `y` components.
    #[must_use]
    pub const fn xy(self) -> Vec2 {
        Vec2::new(self.x, self.y)
    }

    /// The `x` and `z` components — the ground plane of a Y-up world.
    #[must_use]
    pub const fn xz(self) -> Vec2 {
        Vec2::new(self.x, self.z)
    }
}

impl Vec4 {
    /// The unit vector along +X.
    pub const X: Self = Self::new(1.0, 0.0, 0.0, 0.0);
    /// The unit vector along +Y.
    pub const Y: Self = Self::new(0.0, 1.0, 0.0, 0.0);
    /// The unit vector along +Z.
    pub const Z: Self = Self::new(0.0, 0.0, 1.0, 0.0);
    /// The unit vector along +W.
    pub const W: Self = Self::new(0.0, 0.0, 0.0, 1.0);

    /// Drop the `w` component.
    #[must_use]
    pub const fn truncate(self) -> Vec3 {
        Vec3::new(self.x, self.y, self.z)
    }

    /// The first three components (the same as
    /// [`truncate`](Self::truncate)).
    #[must_use]
    pub const fn xyz(self) -> Vec3 {
        Vec3::new(self.x, self.y, self.z)
    }

    /// The homogeneous point this vector names: `xyz / w`. A zero `w`
    /// yields non-finite components.
    #[must_use]
    pub fn project(self) -> Vec3 {
        Vec3::new(self.x / self.w, self.y / self.w, self.z / self.w)
    }
}

/// Indexing by component number, for loops over axes.
macro_rules! vector_index {
    ($name:ident, $($index:literal => $component:ident),+) => {
        impl Index<usize> for $name {
            type Output = f32;
            /// Component by number. An index past the last component is
            /// a contract violation (debug assertion) and answers the
            /// last component.
            fn index(&self, index: usize) -> &f32 {
                debug_assert!(index < [$($index),+].len(), "vector index out of range");
                match index {
                    $($index => &self.$component,)+
                    _ => vector_index!(@last self, $($component),+),
                }
            }
        }

        impl IndexMut<usize> for $name {
            fn index_mut(&mut self, index: usize) -> &mut f32 {
                debug_assert!(index < [$($index),+].len(), "vector index out of range");
                match index {
                    $($index => &mut self.$component,)+
                    _ => vector_index!(@last_mut self, $($component),+),
                }
            }
        }
    };
    (@last $self:ident, $only:ident) => { &$self.$only };
    (@last $self:ident, $first:ident, $($rest:ident),+) => { vector_index!(@last $self, $($rest),+) };
    (@last_mut $self:ident, $only:ident) => { &mut $self.$only };
    (@last_mut $self:ident, $first:ident, $($rest:ident),+) => { vector_index!(@last_mut $self, $($rest),+) };
}

vector_index!(Vec2, 0 => x, 1 => y);
vector_index!(Vec3, 0 => x, 1 => y, 2 => z);
vector_index!(Vec4, 0 => x, 1 => y, 2 => z, 3 => w);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arithmetic_and_dot_products_behave() {
        let a = Vec3::new(1.0, 2.0, 3.0);
        let b = Vec3::new(4.0, -5.0, 6.0);
        assert_eq!(a + b, Vec3::new(5.0, -3.0, 9.0));
        assert_eq!(a - b, Vec3::new(-3.0, 7.0, -3.0));
        assert_eq!(-a, Vec3::new(-1.0, -2.0, -3.0));
        assert_eq!(a * 2.0, Vec3::new(2.0, 4.0, 6.0));
        assert_eq!(b / 2.0, Vec3::new(2.0, -2.5, 3.0));
        assert_eq!(a.dot(b).to_bits(), 12.0f32.to_bits());
    }

    #[test]
    fn cross_products_follow_the_right_hand_rule() {
        assert_eq!(Vec3::X.cross(Vec3::Y), Vec3::Z);
        assert_eq!(Vec3::Y.cross(Vec3::Z), Vec3::X);
        assert_eq!(Vec3::Z.cross(Vec3::X), Vec3::Y);
    }

    #[test]
    fn min_max_clamp_and_lerp_are_componentwise() {
        let a = Vec3::new(1.0, 5.0, -2.0);
        let b = Vec3::new(3.0, 2.0, -4.0);
        assert_eq!(a.min(b), Vec3::new(1.0, 2.0, -4.0));
        assert_eq!(a.max(b), Vec3::new(3.0, 5.0, -2.0));
        assert_eq!(
            Vec3::new(10.0, -10.0, 0.5).clamp(Vec3::splat(0.0), Vec3::splat(1.0)),
            Vec3::new(1.0, 0.0, 0.5)
        );
        assert_eq!(a.lerp(b, 0.0), a);
        assert_eq!(a.lerp(b, 1.0), Vec3::new(3.0, 2.0, -4.0));
    }

    #[test]
    fn normalize_produces_unit_vectors() {
        let n = Vec3::new(3.0, 0.0, 4.0).normalize();
        assert!((n.length() - 1.0).abs() < 1e-6);
        assert_eq!(n, Vec3::new(0.6, 0.0, 0.8));
    }

    #[test]
    fn normalizing_a_directionless_vector_answers_zero() {
        assert_eq!(Vec3::ZERO.normalize(), Vec3::ZERO);
        assert_eq!(Vec2::ZERO.normalize(), Vec2::ZERO);
        assert_eq!(Vec3::new(f32::NAN, 0.0, 0.0).normalize(), Vec3::ZERO);
        assert_eq!(Vec3::ZERO.normalize_or(Vec3::Y), Vec3::Y);
    }

    #[test]
    fn try_normalize_reports_directionless_vectors() {
        assert_eq!(Vec3::ZERO.try_normalize(), None);
        assert_eq!(Vec2::ZERO.try_normalize(), None);
        assert!(Vec3::new(0.0, 2.0, 0.0).try_normalize().is_some());
        assert_eq!(Vec3::splat(f32::INFINITY).try_normalize(), None);
        assert_eq!(Vec3::new(f32::NAN, 1.0, 0.0).try_normalize(), None);
    }

    #[test]
    fn try_normalize_is_accurate_for_subnormal_and_huge_vectors() {
        // Squared length would round to zero here; pre-scaling keeps the
        // direction usable and the result unit-length.
        let tiny = Vec3::new(3.7e-23, 0.0, 0.0)
            .try_normalize()
            .expect("tiny but directed");
        assert!((tiny.length() - 1.0).abs() < 1e-6, "{tiny:?}");
        let even_tinier = Vec3::new(1.0e-38, -1.0e-38, 0.0)
            .try_normalize()
            .expect("subnormal but directed");
        assert!((even_tinier.length() - 1.0).abs() < 1e-6);
        // Squared length would overflow here.
        let huge = Vec3::splat(3.0e38)
            .try_normalize()
            .expect("huge but directed");
        assert!((huge.length() - 1.0).abs() < 1e-6);
    }

    #[test]
    fn the_operator_set_is_complete_and_componentwise() {
        let a = Vec3::new(1.0, 2.0, 3.0);
        let b = Vec3::new(4.0, -5.0, 0.5);
        assert_eq!(a * b, Vec3::new(4.0, -10.0, 1.5));
        assert_eq!(a.component_mul(b), a * b);
        assert_eq!(a / b, Vec3::new(0.25, -0.4, 6.0));
        assert_eq!(2.0 * a, a * 2.0);
        let mut c = a;
        c += b;
        c -= Vec3::ONE;
        c *= 2.0;
        c /= 4.0;
        c *= Vec3::new(1.0, 2.0, 0.0);
        assert_eq!(c, Vec3::new(2.0, -4.0, 0.0));
        assert_eq!(Vec3::from_array(a.to_array()), a);
        assert_eq!(<[f32; 2]>::from(Vec2::from([7.0, 8.0])), [7.0, 8.0]);
        assert_eq!(b.abs(), Vec3::new(4.0, 5.0, 0.5));
        assert_eq!(
            [a, b, Vec3::ONE].into_iter().sum::<Vec3>(),
            Vec3::new(6.0, -2.0, 4.5)
        );
        assert_eq!(a[1].to_bits(), 2.0_f32.to_bits());
        assert_eq!(b.min_element().to_bits(), (-5.0_f32).to_bits());
        assert_eq!(b.max_element().to_bits(), 4.0_f32.to_bits());
        assert_eq!(Vec4::W.to_array(), [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(
            Vec4::new(2.0, 4.0, 6.0, 2.0).project(),
            Vec3::new(1.0, 2.0, 3.0)
        );
        assert!((a.distance(b) - (a - b).length()).abs() < 1e-6);
        assert_eq!(
            Vec3::new(3.0, 0.0, 4.0).clamp_length_max(1.0),
            Vec3::new(0.6, 0.0, 0.8)
        );
        assert_eq!(
            Vec3::ZERO.move_towards(Vec3::new(10.0, 0.0, 0.0), 4.0),
            Vec3::new(4.0, 0.0, 0.0)
        );
    }

    /// Damping lands on its target like the scalar form, even from a
    /// value that dwarfs it.
    #[test]
    fn damping_lands_on_target_whatever_the_magnitudes() {
        let far = Vec3::splat(1e8);
        assert_eq!(far.damp(Vec3::ONE, 50.0, 10.0), Vec3::ONE);
        assert_eq!(far.damp(Vec3::ONE, f32::INFINITY, 0.1), Vec3::ONE);
        assert_eq!(
            Vec2::splat(-1e8).damp(Vec2::ONE, 50.0, 10.0),
            crate::damp(-1e8, 1.0, 50.0, 10.0) * Vec2::ONE
        );
        // Small steps are the classic form, bit for bit.
        let (a, b) = (Vec3::new(1.0, -2.0, 3.0), Vec3::new(4.0, 0.5, -1.0));
        assert_eq!(a.damp(b, 0.5, 0.1), a.lerp(b, 1.0 - (-0.05_f32).exp()));
    }

    /// Long and short vectors normalize to unit length instead of
    /// zero or a slightly long answer; a fraction never reaches one.
    #[test]
    fn normalize_and_fract_hold_at_the_extremes() {
        for v in [
            Vec3::splat(1e20),
            Vec3::new(3e19, 0.0, 0.0),
            Vec3::new(1e-20, 0.0, 0.0),
            Vec3::new(-2e-30, 1e-30, 0.0),
            Vec3::new(f32::MAX, f32::MAX, 0.0),
        ] {
            let unit = v.normalize();
            assert!((unit.length() - 1.0).abs() < 1e-6, "{v:?} -> {unit:?}");
            assert_eq!(v.normalize_or(Vec3::Y), unit);
        }
        assert_eq!(Vec3::new(f32::INFINITY, 1.0, 0.0).normalize(), Vec3::ZERO);
        assert_eq!(Vec3::new(f32::NAN, 1.0, 0.0).normalize(), Vec3::ZERO);
        // Bit for bit the single division in the normal range.
        let v = Vec3::new(0.3, -4.0, 7.5);
        assert_eq!(v.normalize(), v / v.length());
        let f = Vec2::new(-1e-9, 1.5).fract();
        assert!(f.x < 1.0 && f.x >= 0.0 && (f.y - 0.5).abs() < 1e-6, "{f:?}");
        assert!((Vec3::splat(1e30).clamp_length_max(2.0).length() - 2.0).abs() < 1e-6);
        assert_eq!(Vec3::X.clamp_length_max(-1.0), Vec3::ZERO);
        assert_eq!(Vec3::ZERO.move_towards(Vec3::X, -1.0), Vec3::ZERO);
        assert_eq!(Vec3::ONE.damp(Vec3::ZERO, f32::INFINITY, 0.0), Vec3::ONE);
    }

    #[test]
    fn smooth_damp_settles_on_the_target_without_passing_it() {
        let target = Vec3::new(4.0, -2.0, 1.0);
        let (mut position, mut velocity) = (Vec3::ZERO, Vec3::ZERO);
        let mut farthest = 0.0_f32;
        for _ in 0..600 {
            (position, velocity) =
                position.smooth_damp(target, velocity, 0.3, f32::INFINITY, 1.0 / 60.0);
            farthest = farthest.max(position.dot(target) / target.length_squared());
        }
        assert!((position - target).length() < 1e-3, "{position:?}");
        assert!(farthest <= 1.0 + 1e-4, "overshot: {farthest}");
        // A speed limit holds the approach to a straight, capped line.
        let (step, _) = Vec3::ZERO.smooth_damp(target, Vec3::ZERO, 0.3, 1.0, 0.1);
        assert!(step.length() <= 0.1 + 1e-4 && step.cross(target).length() < 1e-4);
    }

    #[test]
    fn geometric_helpers_behave() {
        use core::f32::consts::{FRAC_PI_2, PI};
        let down = Vec3::new(1.0, -1.0, 0.0);
        assert_eq!(down.reflect(Vec3::Y), Vec3::new(1.0, 1.0, 0.0));
        assert_eq!(
            Vec3::new(2.0, 3.0, 4.0).project_onto(Vec3::X * 5.0),
            Vec3::new(2.0, 0.0, 0.0)
        );
        assert_eq!(
            Vec3::new(2.0, 3.0, 4.0).reject_from(Vec3::X),
            Vec3::new(0.0, 3.0, 4.0)
        );
        assert_eq!(Vec3::ONE.project_onto(Vec3::ZERO), Vec3::ZERO);
        assert!((Vec3::X.angle_between(Vec3::Y) - FRAC_PI_2).abs() < 1e-6);
        assert!((Vec3::X.angle_between(-Vec3::X * 3.0) - PI).abs() < 1e-6);
        assert!((Vec3::X.signed_angle(Vec3::Z, Vec3::Y) + FRAC_PI_2).abs() < 1e-6);
        for n in [
            Vec3::X,
            -Vec3::Y,
            Vec3::Z,
            -Vec3::Z,
            Vec3::new(0.6, -0.8, 0.0),
            Vec3::new(0.48, 0.6, -0.64),
        ] {
            let (a, b) = n.any_orthonormal_pair();
            assert!(a.is_normalized() && b.is_normalized(), "{n:?}");
            assert!(a.dot(b).abs() < 1e-6 && a.dot(n).abs() < 1e-6 && b.dot(n).abs() < 1e-6);
            assert!((a.cross(b) - n).length() < 1e-5, "right-handed about {n:?}");
        }
        assert_eq!(
            Vec3::new(2.0, 3.0, 4.0).project_on_plane(Vec3::Y),
            Vec3::new(2.0, 0.0, 4.0)
        );
        let turned = Vec3::X.rotate_towards(Vec3::Y * 3.0, FRAC_PI_2 / 3.0, 0.5);
        assert!((turned.length() - 1.5).abs() < 1e-5);
        assert!((turned.angle_between(Vec3::X) - FRAC_PI_2 / 3.0).abs() < 1e-5);
        assert!(turned.z.abs() < 1e-6 && turned.y > 0.0);
        assert_eq!(
            Vec3::X.rotate_towards(Vec3::Y * 3.0, 9.0, 9.0),
            Vec3::Y * 3.0
        );
        let about_face = Vec3::X.rotate_towards(-Vec3::X, 0.5, 0.0);
        assert!((about_face.angle_between(Vec3::X) - 0.5).abs() < 1e-5);
        let halfway = Vec3::X.slerp(Vec3::Y * 3.0, 0.5);
        assert!((halfway.length() - 2.0).abs() < 1e-5);
        assert!((halfway.normalize() - Vec3::new(1.0, 1.0, 0.0).normalize()).length() < 1e-5);
        assert_eq!(Vec3::new(1.0, 2.0, 3.0).truncate(), Vec2::new(1.0, 2.0));
        assert_eq!(Vec3::new(1.0, 2.0, 3.0).xz(), Vec2::new(1.0, 3.0));

        assert_eq!(Vec2::X.perp(), Vec2::Y);
        assert_eq!(Vec2::X.perp_dot(Vec2::Y).to_bits(), 1.0_f32.to_bits());
        assert!((Vec2::X.rotate(FRAC_PI_2) - Vec2::Y).length() < 1e-6);
        assert!((Vec2::from_angle(0.7).angle() - 0.7).abs() < 1e-6);
        assert!((Vec2::Y.angle_to(Vec2::X) + FRAC_PI_2).abs() < 1e-6);
        assert_eq!(Vec2::new(1.0, 2.0).extend(3.0), Vec3::new(1.0, 2.0, 3.0));
    }

    #[test]
    fn extend_and_truncate_round_trip() {
        let v = Vec3::new(1.0, 2.0, 3.0);
        assert_eq!(v.extend(4.0), Vec4::new(1.0, 2.0, 3.0, 4.0));
        assert_eq!(v.extend(4.0).truncate(), v);
    }
}
