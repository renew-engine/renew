//! Cheap deterministic pseudo-randomness for **presentation**: particle
//! spread, camera shake, sample jitter, per-instance variation.
//!
//! Hash-based, so a value can be drawn from a stream or looked up
//! directly from coordinates with no state at all. The same seed gives
//! the same sequence on every platform. This is not the simulation's
//! random source — simulation crates cannot reach this crate and take
//! their randomness from the caller — and it is not suitable for
//! anything adversarial.

use crate::{Quat, Vec2, Vec3};

/// The golden-ratio increment that walks a 32-bit counter through
/// every value with well-spread high bits.
const WEYL: u32 = 0x9E37_79B9;

/// Scramble 32 bits: every input bit affects every output bit, and
/// distinct inputs give distinct outputs. (The `MurmurHash3` finalizer.)
#[must_use]
pub const fn hash_u32(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x85EB_CA6B);
    x ^= x >> 13;
    x = x.wrapping_mul(0xC2B2_AE35);
    x ^= x >> 16;
    x
}

/// Fold another value into a hash — chain it to hash a tuple.
#[must_use]
pub const fn hash_combine(hash: u32, value: u32) -> u32 {
    hash_u32(hash ^ value.wrapping_mul(WEYL).wrapping_add(WEYL))
}

/// A hash of a 2D integer coordinate and a seed: stateless per-cell
/// randomness for tiles, grid points and noise lattices.
#[must_use]
pub const fn hash_2d(x: i32, y: i32, seed: u32) -> u32 {
    hash_combine(
        hash_combine(hash_u32(seed), x.cast_unsigned()),
        y.cast_unsigned(),
    )
}

/// A hash of a 3D integer coordinate and a seed.
#[must_use]
pub const fn hash_3d(x: i32, y: i32, z: i32, seed: u32) -> u32 {
    hash_combine(hash_2d(x, y, seed), z.cast_unsigned())
}

/// A hash as a float in `[0, 1)`, using its top 24 bits so every
/// result is exactly representable and one is never produced.
#[must_use]
pub const fn hash_to_unit(hash: u32) -> f32 {
    #[expect(
        clippy::cast_precision_loss,
        reason = "the operand has 24 significant bits, which f32 holds exactly"
    )]
    let scaled = (hash >> 8) as f32 * (1.0 / 16_777_216.0);
    scaled
}

/// Element `index` of the Halton low-discrepancy sequence in the given
/// prime `base`, in `[0, 1)`. Bases 2 and 3 together give the
/// well-spread sub-pixel offsets temporal anti-aliasing jitters the
/// projection by. A base below two answers zero.
#[must_use]
pub fn halton(mut index: u32, base: u32) -> f32 {
    if base < 2 {
        return 0.0;
    }
    let inverse_base = 1.0 / f64::from(base);
    let mut fraction = inverse_base;
    let mut result = 0.0_f64;
    while index > 0 {
        result += f64::from(index % base) * fraction;
        index /= base;
        fraction *= inverse_base;
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "narrowing a value in [0, 1) to the f32 the caller draws with"
    )]
    let narrowed = result as f32;
    // Rounding to f32 can land exactly on one; keep the half-open range.
    narrowed.min(f32::from_bits(0x3F7F_FFFF))
}

/// A small, fast pseudo-random stream for presentation code.
///
/// Counter-based: the state is one `u32`, each draw hashes the next
/// counter value, and the period is 2^32. Every stream is a window into
/// that one sequence of 2^32 values: a seed picks where the window
/// starts, so two seeds give streams that look unrelated over the short
/// runs presentation code draws, but two streams overlap once either
/// has drawn as far as the distance between their seeds' starting
/// points. [`fork`](Self::fork) starts a new window elsewhere without
/// disturbing reproducibility. Not for anything that needs independent
/// long streams.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JitterRng {
    state: u32,
}

impl JitterRng {
    /// A stream determined entirely by `seed`.
    #[must_use]
    pub const fn new(seed: u32) -> Self {
        Self {
            state: hash_u32(seed ^ 0x6A09_E667),
        }
    }

    /// A stream for item `index` of a seeded set — one per particle
    /// emitter, per instance, per frame — without drawing from a shared
    /// stream.
    #[must_use]
    pub const fn for_index(seed: u32, index: u32) -> Self {
        Self {
            state: hash_combine(hash_u32(seed), index),
        }
    }

    /// The next 32 random bits.
    pub const fn next_u32(&mut self) -> u32 {
        self.state = self.state.wrapping_add(WEYL);
        hash_u32(self.state)
    }

    /// A float in `[0, 1)`.
    pub const fn next_f32(&mut self) -> f32 {
        hash_to_unit(self.next_u32())
    }

    /// A float in `[-1, 1)`.
    pub const fn signed(&mut self) -> f32 {
        self.next_f32() * 2.0 - 1.0
    }

    /// A float in `[low, high)` (`low` itself when the range is empty).
    pub const fn range(&mut self, low: f32, high: f32) -> f32 {
        low + (high - low) * self.next_f32()
    }

    /// An integer in `0..len`, or zero when `len` is zero. Unbiased to
    /// within `len / 2^32`.
    pub const fn index(&mut self, len: u32) -> u32 {
        // The high half of a 32x32 multiply maps the full range onto
        // 0..len without a division.
        ((self.next_u32() as u64 * len as u64) >> 32) as u32
    }

    /// `true` with the given probability (clamped to `[0, 1]`).
    pub const fn chance(&mut self, probability: f32) -> bool {
        self.next_f32() < probability
    }

    /// An angle in `[0, TAU)` radians.
    pub const fn angle(&mut self) -> f32 {
        self.next_f32() * core::f32::consts::TAU
    }

    /// A unit vector in a uniformly random direction in the plane.
    pub fn on_unit_circle(&mut self) -> Vec2 {
        Vec2::from_angle(self.angle())
    }

    /// A point uniformly distributed over the unit disc.
    pub fn in_unit_circle(&mut self) -> Vec2 {
        // The square root spreads samples evenly by area rather than
        // bunching them at the centre.
        let radius = self.next_f32().sqrt();
        Vec2::from_angle(self.angle()) * radius
    }

    /// A unit vector in a uniformly random direction in space.
    pub fn on_unit_sphere(&mut self) -> Vec3 {
        // Uniform in z and in angle is uniform over the sphere
        // (Archimedes' hat-box theorem).
        let z = self.signed();
        let radius = (1.0 - z * z).max(0.0).sqrt();
        let (sin, cos) = self.angle().sin_cos();
        Vec3::new(radius * cos, radius * sin, z)
    }

    /// A point uniformly distributed inside the unit ball.
    pub fn in_unit_sphere(&mut self) -> Vec3 {
        let radius = self.next_f32().cbrt();
        self.on_unit_sphere() * radius
    }

    /// A unit vector within `half_angle` radians of the unit `axis`,
    /// uniform over that cone — an emission cone or a spread.
    pub fn in_cone(&mut self, axis: Vec3, half_angle: f32) -> Vec3 {
        let cos_limit = half_angle.cos();
        let z = cos_limit + (1.0 - cos_limit) * self.next_f32();
        let radius = (1.0 - z * z).max(0.0).sqrt();
        let (sin, cos) = self.angle().sin_cos();
        let (tangent, bitangent) = axis.any_orthonormal_pair();
        tangent * (radius * cos) + bitangent * (radius * sin) + axis * z
    }

    /// A uniformly random orientation: every rotation equally likely
    /// (Shoemake's subgroup algorithm).
    pub fn rotation(&mut self) -> Quat {
        let u = self.next_f32();
        let (sin_a, cos_a) = self.angle().sin_cos();
        let (sin_b, cos_b) = self.angle().sin_cos();
        let (near, far) = ((1.0 - u).sqrt(), u.sqrt());
        Quat::new(near * sin_a, near * cos_a, far * sin_b, far * cos_b)
    }

    /// A normally distributed float with mean zero and standard
    /// deviation one (Box–Muller).
    pub fn gaussian(&mut self) -> f32 {
        // 1 - u is in (0, 1], so the logarithm is finite.
        let magnitude = (-2.0 * (1.0 - self.next_f32()).ln()).sqrt();
        magnitude * self.angle().cos()
    }

    /// An independent stream split off this one. The parent advances by
    /// one draw, so the fork and later parent draws stay reproducible.
    #[must_use]
    pub const fn fork(&mut self) -> Self {
        Self {
            state: hash_u32(self.next_u32() ^ 0xBB67_AE85),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams_are_reproducible_and_seed_dependent() {
        let mut a = JitterRng::new(7);
        let mut b = JitterRng::new(7);
        let mut c = JitterRng::new(8);
        let first: Vec<u32> = (0..8).map(|_| a.next_u32()).collect();
        assert_eq!(first, (0..8).map(|_| b.next_u32()).collect::<Vec<_>>());
        assert_ne!(first, (0..8).map(|_| c.next_u32()).collect::<Vec<_>>());
        let mut fork = a.fork();
        assert_ne!(fork.next_u32(), a.next_u32());
        assert_ne!(JitterRng::for_index(7, 0), JitterRng::for_index(7, 1));
        assert_eq!(hash_2d(3, -4, 9), hash_2d(3, -4, 9));
        assert_ne!(hash_2d(3, -4, 9), hash_2d(-4, 3, 9));
        assert_ne!(hash_3d(1, 2, 3, 0), hash_3d(1, 2, 4, 0));
    }

    /// Not a statistical suite: the ranges hold and the mean is where a
    /// uniform source puts it.
    #[test]
    fn draws_stay_in_range_and_are_roughly_uniform() {
        let mut rng = JitterRng::new(0x00C0_FFEE);
        let mut sum = 0.0;
        let mut buckets = [0_u32; 8];
        for _ in 0..8000 {
            let value = rng.next_f32();
            assert!((0.0..1.0).contains(&value));
            sum += value;
            buckets[rng.index(8) as usize] += 1;
        }
        assert!((sum / 8000.0 - 0.5).abs() < 0.02, "{sum}");
        assert!(
            buckets.iter().all(|&count| (850..1150).contains(&count)),
            "{buckets:?}"
        );
        assert_eq!(rng.index(0), 0);
        let mut centroid = Vec3::ZERO;
        for _ in 0..2000 {
            let direction = rng.on_unit_sphere();
            assert!(direction.is_normalized());
            centroid += direction;
            assert!(rng.in_unit_circle().length() <= 1.0);
            assert!(rng.in_unit_sphere().length() <= 1.0 + 1e-6);
            let spread = rng.in_cone(Vec3::Y, 0.3);
            assert!(spread.is_normalized() && spread.angle_between(Vec3::Y) <= 0.3 + 1e-4);
            let ranged = rng.range(-3.0, 5.0);
            assert!((-3.0..5.0).contains(&ranged));
            assert!(rng.gaussian().is_finite());
            assert!(rng.rotation().is_normalized());
        }
        assert!((centroid / 2000.0).length() < 0.06);
        assert_eq!(hash_to_unit(u32::MAX).to_bits(), 0x3F7F_FFFF);
    }

    #[test]
    fn halton_fills_the_interval_in_the_known_order() {
        let base2: Vec<f32> = (1..=4).map(|i| halton(i, 2)).collect();
        assert_eq!(base2, [0.5, 0.25, 0.75, 0.125]);
        assert!((halton(1, 3) - 1.0 / 3.0).abs() < 1e-7);
        assert!((halton(5, 3) - 7.0 / 9.0).abs() < 1e-7);
        assert_eq!(halton(0, 2).to_bits(), 0.0_f32.to_bits());
        assert!(halton(u32::MAX, 2) < 1.0);
    }
}
