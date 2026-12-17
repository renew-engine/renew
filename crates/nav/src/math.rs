//! Small shared helpers: exact orientation tests, guarded division, hashing.

use renew_fixed::{Fixed, Vec2, Vec3, Wide};

/// `sqrt(2)` rounded to the nearest representable value: the cost of one
/// diagonal grid step.
pub(crate) const SQRT2: Fixed = Fixed::from_bits(92_682);

/// FNV-1a over 64-bit words, the digest every state in this crate uses.
pub(crate) struct Fnv(u64);

impl Fnv {
    pub(crate) const fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    pub(crate) fn word(&mut self, value: u64) {
        self.0 ^= value;
        self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
    }

    pub(crate) fn fixed(&mut self, value: Fixed) {
        self.word(value.to_bits().cast_unsigned());
    }

    pub(crate) fn vec2(&mut self, value: Vec2) {
        self.fixed(value.x);
        self.fixed(value.y);
    }

    pub(crate) fn vec3(&mut self, value: Vec3) {
        self.fixed(value.x);
        self.fixed(value.y);
        self.fixed(value.z);
    }

    pub(crate) const fn finish(&self) -> u64 {
        self.0
    }
}

/// The exact 2D cross product `a × b`, at full width.
pub(crate) fn cross_wide(a: Vec2, b: Vec2) -> Wide {
    a.x.wide_mul(b.y) - a.y.wide_mul(b.x)
}

/// The exact sign of `(b - a) × (c - a)`: positive when `c` is to the left of
/// the directed line `a -> b` (counter-clockwise), zero when collinear.
pub(crate) fn orient(a: Vec2, b: Vec2, c: Vec2) -> i32 {
    cross_wide(b - a, c - a).signum()
}

/// `numerator / denominator`, or `fallback` when the divisor is zero or the
/// quotient does not fit. Rounds like `Fixed` division (to nearest, ties away
/// from zero); numerators of ordinary size take a 64-bit path that gives the
/// same bits several times faster.
pub(crate) fn div_or(numerator: Fixed, denominator: Fixed, fallback: Fixed) -> Fixed {
    let (a, b) = (numerator.to_bits(), denominator.to_bits());
    if b == 0 {
        return fallback;
    }
    if a.unsigned_abs() >= 1 << 46 {
        return numerator.checked_div(denominator).unwrap_or(fallback);
    }
    let (top, bottom) = (a.unsigned_abs() << 16, b.unsigned_abs());
    let remainder = top % bottom;
    let quotient = top / bottom + u64::from(remainder >= bottom - remainder);
    let magnitude = quotient.cast_signed();
    Fixed::from_bits(if (a < 0) == (b < 0) {
        magnitude
    } else {
        -magnitude
    })
}

/// The square root, floored; zero for a negative value. The same bits as
/// `Fixed::sqrt`, through a 64-bit root where the value allows.
pub(crate) fn sqrt(value: Fixed) -> Fixed {
    let raw = value.to_bits();
    if raw <= 0 {
        Fixed::ZERO
    } else if raw < 1 << 47 {
        Fixed::from_bits((raw.cast_unsigned() << 16).isqrt().cast_signed())
    } else {
        value.checked_sqrt().unwrap_or(Fixed::ZERO)
    }
}

/// The length of `v`, floored: the same bits as `Vec2::length`, through a
/// 64-bit root for vectors shorter than 65536 units.
pub(crate) fn length(v: Vec2) -> Fixed {
    match u64::try_from(v.length_squared_wide().to_bits()) {
        Ok(squared) => Fixed::from_bits(squared.isqrt().cast_signed()),
        Err(_) => v.length(),
    }
}

/// A unit vector along `v`, or `None` for the zero vector.
///
/// The vector is scaled up to thirty significant bits before its length is
/// taken, so short vectors keep their direction, and everything stays in
/// 64-bit arithmetic.
pub(crate) fn normalize(v: Vec2) -> Option<Vec2> {
    let (x, y) = (v.x.to_bits(), v.y.to_bits());
    let largest = x.unsigned_abs().max(y.unsigned_abs());
    if largest == 0 {
        return None;
    }
    if largest >= 1 << 30 {
        return v.normalize();
    }
    let shift = largest.leading_zeros() - 34;
    let (sx, sy) = (x << shift, y << shift);
    let scaled_length = (sx * sx + sy * sy).cast_unsigned().isqrt().cast_signed();
    let unit = |component: i64| {
        let top = component.abs() << 16;
        let remainder = top % scaled_length;
        let quotient = top / scaled_length + i64::from(remainder >= scaled_length - remainder);
        Fixed::from_bits(if component < 0 { -quotient } else { quotient })
    };
    Some(Vec2::new(unit(sx), unit(sy)))
}

/// `value` limited to `[low, high]` without the ordering assertion of
/// `Fixed::clamp`: when the bounds cross, `low` wins.
pub(crate) fn clamp(value: Fixed, low: Fixed, high: Fixed) -> Fixed {
    value.min(high).max(low)
}

/// `v` shortened to at most `max` long.
pub(crate) fn clamp_length(v: Vec2, max: Fixed) -> Vec2 {
    if v.length_squared_wide() <= max.wide_mul(max) {
        return v;
    }
    v * div_or(max, length(v), Fixed::ZERO)
}

/// The point of segment `a..b` closest to `p`, and its parameter in `[0, 1]`.
pub(crate) fn closest_on_segment(p: Vec2, a: Vec2, b: Vec2) -> (Vec2, Fixed) {
    let ab = b - a;
    let denominator = ab.length_squared();
    if denominator == Fixed::ZERO {
        return (a, Fixed::ZERO);
    }
    let t = clamp(
        div_or((p - a).dot(ab), denominator, Fixed::ZERO),
        Fixed::ZERO,
        Fixed::ONE,
    );
    (a + ab * t, t)
}

/// The navigation-plane projection of a world point: `(x, z)`.
pub(crate) fn xz(p: Vec3) -> Vec2 {
    Vec2::new(p.x, p.z)
}

#[cfg(test)]
mod tests {
    use super::*;
    use renew_rng::{Rng, Seed, StreamId};

    /// A value with a random number of significant bits, either sign.
    fn sample(rng: &mut Rng) -> Fixed {
        let bits = rng.next_u32() % 62;
        let magnitude = (rng.next_u64() >> (63 - bits)).cast_signed();
        Fixed::from_bits(if rng.next_bool() {
            magnitude
        } else {
            -magnitude
        })
    }

    #[test]
    fn the_64_bit_paths_give_the_bits_of_the_wide_ones() {
        let mut rng = Rng::new(Seed::from_u64(5), StreamId::from_name("math"));
        for _ in 0..20_000 {
            let (a, b) = (sample(&mut rng), sample(&mut rng));
            let fallback = Fixed::from_int(-7);
            assert_eq!(
                div_or(a, b, fallback),
                a.checked_div(b).unwrap_or(fallback),
                "{a:?} / {b:?}"
            );
            assert_eq!(
                sqrt(a),
                a.checked_sqrt().unwrap_or(Fixed::ZERO),
                "sqrt {a:?}"
            );
            // Components small enough that the square cannot saturate.
            let v = Vec2::new(
                Fixed::from_bits(a.to_bits() >> 20),
                Fixed::from_bits(b.to_bits() >> 20),
            );
            assert_eq!(length(v), v.length(), "length {v:?}");
            if let Some(unit) = normalize(v) {
                let error = (unit.length_squared() - Fixed::ONE).abs();
                assert!(error <= Fixed::from_bits(8), "normalize {v:?} -> {unit:?}");
                assert!(
                    unit.cross(v).abs() <= v.length() * Fixed::from_bits(4) + Fixed::from_bits(4)
                );
                assert!(unit.dot(v) >= Fixed::ZERO);
            } else {
                assert_eq!(v, Vec2::ZERO);
            }
        }
    }
}
