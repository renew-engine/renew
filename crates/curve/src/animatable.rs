//! The values motion tools can move: scalars, vectors, rotations and
//! colours behind one small trait.

use renew_math::{Color, Quat, Vec2, Vec3, Vec4};

use crate::num::saturate;

/// A value that curves, tweens and springs can drive.
///
/// The arithmetic (`add`, `scale`) treats the value as a point in a
/// linear space, which is what tangents, velocities and cubic blends
/// need. [`Animatable::lerp`] is the *intended* interpolation and may be
/// something better than the linear form — rotations interpolate along
/// the shortest arc.
pub trait Animatable: Copy {
    /// The additive zero: the tangent of a flat key, a spring at rest.
    const ZERO: Self;
    /// What an empty curve evaluates to: zero for scalars and vectors,
    /// the identity rotation, opaque white for a colour.
    const REST: Self;
    /// How many `f32`s the plain-data form takes (at most eight).
    const COMPONENTS: usize;

    /// Component-wise sum.
    #[must_use]
    fn add(self, other: Self) -> Self;

    /// Every component multiplied by `factor`.
    #[must_use]
    fn scale(self, factor: f32) -> Self;

    /// The interpolation from `a` (at `t = 0`) to `b` (at `t = 1`).
    /// Not clamped: `t` outside `[0, 1]` extrapolates.
    #[must_use]
    fn lerp(a: Self, b: Self, t: f32) -> Self {
        a.scale(1.0 - t).add(b.scale(t))
    }

    /// The rate of change of [`Animatable::lerp`] with respect to `t`.
    /// For the linear form this is simply `b − a`.
    #[must_use]
    fn lerp_derivative(a: Self, b: Self, _t: f32) -> Self {
        b.sub(a)
    }

    /// Repairs a value produced by raw arithmetic: rotations
    /// renormalise, everything else is returned unchanged.
    #[must_use]
    fn finish(self) -> Self {
        self
    }

    /// The representation of `self` closest to `reference`. Only
    /// rotations have more than one: a quaternion and its negation are
    /// the same rotation, and arithmetic must use the nearer one.
    #[must_use]
    fn near(self, _reference: Self) -> Self {
        self
    }

    /// Writes the components into `out[..Self::COMPONENTS]`.
    fn write(self, out: &mut [f32]);

    /// Reads a value from `data[..Self::COMPONENTS]`; missing
    /// components read as zero.
    #[must_use]
    fn read(data: &[f32]) -> Self;

    /// `self − other`, component-wise.
    #[must_use]
    fn sub(self, other: Self) -> Self {
        self.add(other.scale(-1.0))
    }
}

/// Scratch size for per-component work; [`Animatable::COMPONENTS`] is
/// documented not to exceed it.
pub(crate) const MAX_COMPONENTS: usize = 8;

/// The components of `value`, zero past [`Animatable::COMPONENTS`].
#[inline]
pub(crate) fn components<T: Animatable>(value: T) -> [f32; MAX_COMPONENTS] {
    let mut out = [0.0; MAX_COMPONENTS];
    value.write(&mut out);
    out
}

/// The components of `value` widened to `f64`, for arithmetic whose
/// intermediate results may lie beyond `f32`'s range.
#[inline]
pub(crate) fn wide<T: Animatable>(value: T) -> [f64; MAX_COMPONENTS] {
    components(value).map(f64::from)
}

/// Whether every component of `value` is finite.
#[inline]
pub(crate) fn all_finite<T: Animatable>(value: T) -> bool {
    components(value)[..T::COMPONENTS.min(MAX_COMPONENTS)]
        .iter()
        .all(|c| c.is_finite())
}

/// A value from per-component `f64` results, each saturated to `f32`'s
/// finite range (not-a-number reads as zero).
#[inline]
pub(crate) fn narrow<T: Animatable>(parts: [f64; MAX_COMPONENTS]) -> T {
    T::read(&parts.map(saturate)[..T::COMPONENTS.min(MAX_COMPONENTS)])
}

#[inline]
fn component(data: &[f32], index: usize) -> f32 {
    data.get(index).copied().unwrap_or(0.0)
}

#[inline]
fn put(out: &mut [f32], index: usize, value: f32) {
    if let Some(slot) = out.get_mut(index) {
        *slot = value;
    }
}

impl Animatable for f32 {
    const ZERO: Self = 0.0;
    const REST: Self = 0.0;
    const COMPONENTS: usize = 1;

    fn add(self, other: Self) -> Self {
        self + other
    }

    fn scale(self, factor: f32) -> Self {
        self * factor
    }

    fn lerp(a: Self, b: Self, t: f32) -> Self {
        a + (b - a) * t
    }

    fn write(self, out: &mut [f32]) {
        put(out, 0, self);
    }

    fn read(data: &[f32]) -> Self {
        component(data, 0)
    }
}

impl Animatable for Vec2 {
    const ZERO: Self = Vec2::new(0.0, 0.0);
    const REST: Self = Vec2::new(0.0, 0.0);
    const COMPONENTS: usize = 2;

    fn add(self, other: Self) -> Self {
        self + other
    }

    fn scale(self, factor: f32) -> Self {
        self * factor
    }

    fn lerp(a: Self, b: Self, t: f32) -> Self {
        a + (b - a) * t
    }

    fn write(self, out: &mut [f32]) {
        put(out, 0, self.x);
        put(out, 1, self.y);
    }

    fn read(data: &[f32]) -> Self {
        Vec2::new(component(data, 0), component(data, 1))
    }
}

impl Animatable for Vec3 {
    const ZERO: Self = Vec3::new(0.0, 0.0, 0.0);
    const REST: Self = Vec3::new(0.0, 0.0, 0.0);
    const COMPONENTS: usize = 3;

    fn add(self, other: Self) -> Self {
        self + other
    }

    fn scale(self, factor: f32) -> Self {
        self * factor
    }

    fn lerp(a: Self, b: Self, t: f32) -> Self {
        a + (b - a) * t
    }

    fn write(self, out: &mut [f32]) {
        put(out, 0, self.x);
        put(out, 1, self.y);
        put(out, 2, self.z);
    }

    fn read(data: &[f32]) -> Self {
        Vec3::new(component(data, 0), component(data, 1), component(data, 2))
    }
}

impl Animatable for Vec4 {
    const ZERO: Self = Vec4::new(0.0, 0.0, 0.0, 0.0);
    const REST: Self = Vec4::new(0.0, 0.0, 0.0, 0.0);
    const COMPONENTS: usize = 4;

    fn add(self, other: Self) -> Self {
        self + other
    }

    fn scale(self, factor: f32) -> Self {
        self * factor
    }

    fn lerp(a: Self, b: Self, t: f32) -> Self {
        a + (b - a) * t
    }

    fn write(self, out: &mut [f32]) {
        put(out, 0, self.x);
        put(out, 1, self.y);
        put(out, 2, self.z);
        put(out, 3, self.w);
    }

    fn read(data: &[f32]) -> Self {
        Vec4::new(
            component(data, 0),
            component(data, 1),
            component(data, 2),
            component(data, 3),
        )
    }
}

/// Linear RGBA as a bare array — the shape colour data takes at a
/// vertex or uniform boundary. Blends component-wise.
impl Animatable for [f32; 4] {
    const ZERO: Self = [0.0; 4];
    const REST: Self = [1.0; 4];
    const COMPONENTS: usize = 4;

    fn add(self, other: Self) -> Self {
        [
            self[0] + other[0],
            self[1] + other[1],
            self[2] + other[2],
            self[3] + other[3],
        ]
    }

    fn scale(self, factor: f32) -> Self {
        self.map(|value| value * factor)
    }

    fn write(self, out: &mut [f32]) {
        for (index, value) in self.into_iter().enumerate() {
            put(out, index, value);
        }
    }

    fn read(data: &[f32]) -> Self {
        [
            component(data, 0),
            component(data, 1),
            component(data, 2),
            component(data, 3),
        ]
    }
}

/// Linear RGBA with straight alpha, blended component-wise.
impl Animatable for Color {
    const ZERO: Self = Color::rgba(0.0, 0.0, 0.0, 0.0);
    const REST: Self = Color::WHITE;
    const COMPONENTS: usize = 4;

    fn add(self, other: Self) -> Self {
        Color::rgba(
            self.r + other.r,
            self.g + other.g,
            self.b + other.b,
            self.a + other.a,
        )
    }

    fn scale(self, factor: f32) -> Self {
        Color::rgba(
            self.r * factor,
            self.g * factor,
            self.b * factor,
            self.a * factor,
        )
    }

    fn lerp(a: Self, b: Self, t: f32) -> Self {
        Color::lerp(a, b, t)
    }

    fn write(self, out: &mut [f32]) {
        put(out, 0, self.r);
        put(out, 1, self.g);
        put(out, 2, self.b);
        put(out, 3, self.a);
    }

    fn read(data: &[f32]) -> Self {
        Color::rgba(
            component(data, 0),
            component(data, 1),
            component(data, 2),
            component(data, 3),
        )
    }
}

/// Rotations: `lerp` is the shortest-arc slerp; the raw arithmetic is
/// component-wise and is repaired by `finish`.
impl Animatable for Quat {
    const ZERO: Self = Quat::new(0.0, 0.0, 0.0, 0.0);
    const REST: Self = Quat::IDENTITY;
    const COMPONENTS: usize = 4;

    fn add(self, other: Self) -> Self {
        Quat::new(
            self.x + other.x,
            self.y + other.y,
            self.z + other.z,
            self.w + other.w,
        )
    }

    fn scale(self, factor: f32) -> Self {
        Quat::new(
            self.x * factor,
            self.y * factor,
            self.z * factor,
            self.w * factor,
        )
    }

    fn lerp(a: Self, b: Self, t: f32) -> Self {
        a.slerp(b, t)
    }

    /// The component-wise rate of the slerp: for an arc of angle θ,
    /// `θ / sin θ · (cos(tθ)·b − cos((1 − t)θ)·a)`.
    fn lerp_derivative(a: Self, b: Self, t: f32) -> Self {
        let b = b.near(a);
        let cosine = a.dot(b).min(1.0);
        if cosine > 0.9995 {
            // The arc is a chord to within rounding.
            return b.sub(a);
        }
        let theta = cosine.acos();
        let scale = theta / theta.sin();
        b.scale(scale * (t * theta).cos())
            .sub(a.scale(scale * ((1.0 - t) * theta).cos()))
    }

    fn finish(self) -> Self {
        self.normalize_or_identity()
    }

    fn near(self, reference: Self) -> Self {
        if self.dot(reference) < 0.0 {
            Quat::new(-self.x, -self.y, -self.z, -self.w)
        } else {
            self
        }
    }

    fn write(self, out: &mut [f32]) {
        put(out, 0, self.x);
        put(out, 1, self.y);
        put(out, 2, self.z);
        put(out, 3, self.w);
    }

    fn read(data: &[f32]) -> Self {
        Quat::new(
            component(data, 0),
            component(data, 1),
            component(data, 2),
            component(data, 3),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotations_take_the_short_way_and_their_slerp_rate_is_right() {
        let axis = Vec3::new(0.0, 1.0, 0.0);
        let a = Quat::IDENTITY;
        let b = Quat::from_axis_angle(axis, 1.2);
        let negated = Quat::new(-b.x, -b.y, -b.z, -b.w);
        let half = <Quat as Animatable>::lerp(a, negated, 0.5);
        let expected = Quat::from_axis_angle(axis, 0.6);
        assert!(half.dot(expected).abs() > 0.9999, "{half:?}");
        assert!((half.dot(half) - 1.0).abs() < 1e-5);
        // The analytic rate against a central difference.
        let h = 1.0e-3;
        for t in [0.1f32, 0.5, 0.9] {
            let ahead = <Quat as Animatable>::lerp(a, negated, t + h);
            let behind = <Quat as Animatable>::lerp(a, negated, t - h);
            let numeric = ahead.sub(behind).scale(0.5 / h);
            let analytic = <Quat as Animatable>::lerp_derivative(a, negated, t);
            let gap = analytic.sub(numeric);
            assert!(gap.dot(gap).sqrt() < 1e-3, "{analytic:?} {numeric:?}");
        }
    }

    /// Writes `a` and `b`, then checks `add`, `scale`, `sub`, `lerp` and
    /// the linear `lerp_derivative` through their component forms.
    fn check_linear<T: Animatable>(a: T, b: T, blends_linearly: bool) {
        let n = T::COMPONENTS;
        let (ca, cb) = (components(a), components(b));
        let sum = components(a.add(b));
        let scaled = components(a.scale(2.0));
        let diff = components(b.sub(a));
        let mid = components(<T as Animatable>::lerp(a, b, 0.25));
        let rate = components(<T as Animatable>::lerp_derivative(a, b, 0.3));
        for i in 0..n {
            assert!((sum[i] - (ca[i] + cb[i])).abs() < 1e-6, "add {i}");
            assert!((scaled[i] - ca[i] * 2.0).abs() < 1e-6, "scale {i}");
            assert!((diff[i] - (cb[i] - ca[i])).abs() < 1e-6, "sub {i}");
            if blends_linearly {
                let want = ca[i] + (cb[i] - ca[i]) * 0.25;
                assert!((mid[i] - want).abs() < 1e-6, "lerp {i}");
                assert!((rate[i] - (cb[i] - ca[i])).abs() < 1e-6, "rate {i}");
            }
        }
        // Reading the written form gives the value back; missing
        // components read as zero.
        let back = components(T::read(&ca[..n]));
        assert_eq!(&back[..n], &ca[..n]);
        let short = components(T::read(&ca[..1]));
        assert_eq!(short[0], ca[0]);
        assert!(short[1..n].iter().all(|c| *c == 0.0));
        // A destination shorter than the value is filled as far as it goes.
        let mut tiny = [9.0f32; 1];
        a.write(&mut tiny);
        assert_eq!(tiny[0], ca[0]);
    }

    #[test]
    fn every_value_type_blends_and_round_trips_its_components() {
        check_linear(1.5f32, -2.0, true);
        check_linear(Vec2::new(1.0, 2.0), Vec2::new(-3.0, 4.0), true);
        check_linear(Vec3::new(1.0, 2.0, 3.0), Vec3::new(-3.0, 4.0, 0.5), true);
        check_linear(
            Vec4::new(1.0, 2.0, 3.0, 4.0),
            Vec4::new(-3.0, 4.0, 0.5, 2.0),
            true,
        );
        check_linear([0.1f32, 0.2, 0.3, 0.4], [0.9, 0.5, 0.0, 1.0], true);
        check_linear(
            Color::rgba(0.1, 0.2, 0.3, 0.4),
            Color::rgba(0.9, 0.5, 0.0, 1.0),
            true,
        );
        check_linear(
            Quat::new(0.1, 0.2, 0.3, 0.4),
            Quat::new(0.4, 0.3, 0.2, 0.1),
            false,
        );
    }

    #[test]
    fn rest_values_and_near_are_what_the_docs_say() {
        assert_eq!(<[f32; 4] as Animatable>::REST, [1.0; 4]);
        assert_eq!(<[f32; 4] as Animatable>::ZERO, [0.0; 4]);
        assert_eq!(Color::REST.a, 1.0);
        assert_eq!(Color::ZERO.a, 0.0);
        assert_eq!(Quat::REST.w, 1.0);
        // A rotation and its negation: `near` picks the one on the
        // reference's side.
        let q = Quat::new(0.0, 0.0, 0.0, -1.0);
        assert_eq!(q.near(Quat::IDENTITY).w, 1.0);
        assert_eq!(Quat::IDENTITY.near(Quat::IDENTITY).w, 1.0);
        // Nearly identical rotations take the chord form of the rate.
        let b = Quat::from_axis_angle(Vec3::new(0.0, 1.0, 0.0), 0.01);
        let rate = <Quat as Animatable>::lerp_derivative(Quat::IDENTITY, b, 0.5);
        assert!((rate.y - b.y).abs() < 1e-6);
    }

    #[test]
    fn hostile_values_never_panic() {
        let bad = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            0.0,
            -1.0,
            1.0e30,
        ];
        for x in bad {
            for t in bad {
                let q = Quat::new(x, t, 0.0, 1.0);
                let _ = <Quat as Animatable>::lerp(q, Quat::IDENTITY, t);
                let _ = <Quat as Animatable>::lerp_derivative(q, Quat::IDENTITY, t);
                let _ = q.finish().near(Quat::IDENTITY);
                let _ = <f32 as Animatable>::lerp(x, t, t);
                let _ = <Color as Animatable>::lerp(Color::rgba(x, t, x, t), Color::WHITE, x);
                let mut out = [0.0f32; 2];
                Vec4::new(x, t, x, t).write(&mut out);
                let _ = Vec3::read(&out[..1]);
            }
        }
    }
}
