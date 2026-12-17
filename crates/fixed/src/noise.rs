//! Coherent noise, in fixed point: the same terrain, cave or gust on every
//! machine.
//!
//! A simulation that generates part of its world — heights that bodies
//! collide with, ore that an economy counts — needs noise that is a pure
//! integer function of its inputs. Everything here is: a hash of the lattice
//! cell and a seed, a quintic blend between cells, and nothing else.
//!
//! Two kinds are offered. **Value noise** blends a random height per lattice
//! point: cheap, and visibly blocky at one octave. **Gradient noise** blends
//! a random slope per lattice point: zero at every lattice point, with
//! features of even size in every direction — the one to reach for. Both
//! return values in `[-1, 1]` and have a period of 2⁶⁴ cells, which is to
//! say none.
//!
//! [`fbm2`] and [`fbm3`] sum octaves of gradient noise for the usual
//! cloud-and-mountain look.

use crate::numeric::round_shift_by;
use crate::scalar::narrow;
use crate::{Fixed, Vec2, Vec3};

/// One step of a 64-bit avalanche: every input bit affects every output bit.
const fn mix(mut state: u64) -> u64 {
    state ^= state >> 30;
    state = state.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    state ^= state >> 27;
    state = state.wrapping_mul(0x94d0_49bb_1331_11eb);
    state ^ (state >> 31)
}

/// A well-mixed 64-bit hash of a lattice cell and a seed.
///
/// Useful on its own for anything that should be random per cell and the
/// same every time: which prop stands on a tile, whether a chunk has a cave.
#[must_use]
pub const fn cell_hash(seed: u64, x: i64, y: i64, z: i64) -> u64 {
    let state = mix(seed ^ 0x9e37_79b9_7f4a_7c15);
    let state = mix(state.wrapping_add(x.cast_unsigned()));
    let state = mix(state.wrapping_add(y.cast_unsigned()));
    mix(state.wrapping_add(z.cast_unsigned()))
}

/// The lattice cell a coordinate is in, and how far into it, as a raw Q16
/// fraction in `[0, 65536)`.
const fn split(coordinate: Fixed) -> (i64, i128) {
    (
        coordinate.floor_int(),
        (coordinate.to_bits() & 0xffff) as i128,
    )
}

/// The quintic blend `6t⁵ − 15t⁴ + 10t³` of a raw Q16 fraction, as a raw
/// Q16 weight. Flat at both ends to the second derivative, so the joins
/// between cells do not show as creases.
const fn fade(t: i128) -> i128 {
    // t³ at Q48 times (6t² − 15t + 10) at Q32.
    let polynomial = 6 * t * t - ((15 * t) << 16) + (10 << 32);
    round_shift_by(t * t * t * polynomial, 64)
}

/// A random height in `[-1, 1)` for a lattice point, as a raw Q16 value.
const fn lattice_value(hash: u64) -> i128 {
    (hash >> 47) as i128 - (1 << 16)
}

/// The result of a blend at Q`shift`, rounded and held to `[-1, 1]`.
fn finish(total: i128, shift: u32) -> Fixed {
    Fixed::from_bits(narrow(round_shift_by(total, shift))).clamp(-Fixed::ONE, Fixed::ONE)
}

/// Value noise in two dimensions: a smooth blend of one random height per
/// lattice point. In `[-1, 1]`.
#[must_use]
pub fn value2(seed: u64, p: Vec2) -> Fixed {
    let ((cell_x, fx), (cell_y, fy)) = (split(p.x), split(p.y));
    let (u, v) = (fade(fx), fade(fy));
    let mut total = 0i128;
    for (dy, weight_y) in [(0, (1 << 16) - v), (1, v)] {
        for (dx, weight_x) in [(0, (1 << 16) - u), (1, u)] {
            let hash = cell_hash(seed, cell_x.wrapping_add(dx), cell_y.wrapping_add(dy), 0);
            total += lattice_value(hash) * weight_x * weight_y;
        }
    }
    finish(total, 32)
}

/// Value noise in three dimensions. In `[-1, 1]`.
#[must_use]
pub fn value3(seed: u64, p: Vec3) -> Fixed {
    let ((cell_x, fx), (cell_y, fy), (cell_z, fz)) = (split(p.x), split(p.y), split(p.z));
    let (u, v, w) = (fade(fx), fade(fy), fade(fz));
    let mut total = 0i128;
    for (dz, weight_z) in [(0, (1 << 16) - w), (1, w)] {
        for (dy, weight_y) in [(0, (1 << 16) - v), (1, v)] {
            for (dx, weight_x) in [(0, (1 << 16) - u), (1, u)] {
                let hash = cell_hash(
                    seed,
                    cell_x.wrapping_add(dx),
                    cell_y.wrapping_add(dy),
                    cell_z.wrapping_add(dz),
                );
                total += lattice_value(hash) * weight_x * weight_y * weight_z;
            }
        }
    }
    finish(total, 48)
}

/// Eight directions of equal length in the plane: the axes at 181 and the
/// diagonals at 128 a side (128·√2 = 181.02).
const GRADIENTS_2D: [(i128, i128); 8] = [
    (181, 0),
    (128, 128),
    (0, 181),
    (-128, 128),
    (-181, 0),
    (-128, -128),
    (0, -181),
    (128, -128),
];

/// The twelve directions from the centre of a cube to its edges, which have
/// equal length and no axis in common with the lattice.
const GRADIENTS_3D: [(i128, i128, i128); 12] = [
    (1, 1, 0),
    (-1, 1, 0),
    (1, -1, 0),
    (-1, -1, 0),
    (1, 0, 1),
    (-1, 0, 1),
    (1, 0, -1),
    (-1, 0, -1),
    (0, 1, 1),
    (0, -1, 1),
    (0, 1, -1),
    (0, -1, -1),
];

/// Gradient noise in two dimensions: a smooth blend of one random slope per
/// lattice point. Zero at every lattice point; in `[-1, 1]`.
#[must_use]
pub fn gradient2(seed: u64, p: Vec2) -> Fixed {
    let ((cell_x, fx), (cell_y, fy)) = (split(p.x), split(p.y));
    let (u, v) = (fade(fx), fade(fy));
    let mut total = 0i128;
    for (dy, weight_y) in [(0i64, (1 << 16) - v), (1, v)] {
        for (dx, weight_x) in [(0i64, (1 << 16) - u), (1, u)] {
            let hash = cell_hash(seed, cell_x.wrapping_add(dx), cell_y.wrapping_add(dy), 0);
            let (gx, gy) = GRADIENTS_2D[(hash >> 61) as usize];
            // The offset from this corner to the point, dotted with its slope.
            let ramp = gx * (fx - (i128::from(dx) << 16)) + gy * (fy - (i128::from(dy) << 16));
            total += ramp * weight_x * weight_y;
        }
    }
    // Unit slopes would span ±√2/2; these are 181 long, and 181/√2 is 128,
    // so seven more bits down brings the span to ±1.
    finish(total, 32 + 7)
}

/// Gradient noise in three dimensions. Zero at every lattice point; in
/// `[-1, 1]`.
#[must_use]
pub fn gradient3(seed: u64, p: Vec3) -> Fixed {
    let ((cell_x, fx), (cell_y, fy), (cell_z, fz)) = (split(p.x), split(p.y), split(p.z));
    let (u, v, w) = (fade(fx), fade(fy), fade(fz));
    let mut total = 0i128;
    for (dz, weight_z) in [(0i64, (1 << 16) - w), (1, w)] {
        for (dy, weight_y) in [(0i64, (1 << 16) - v), (1, v)] {
            for (dx, weight_x) in [(0i64, (1 << 16) - u), (1, u)] {
                let hash = cell_hash(
                    seed,
                    cell_x.wrapping_add(dx),
                    cell_y.wrapping_add(dy),
                    cell_z.wrapping_add(dz),
                );
                // The top 32 bits scaled to 0..12 without a modulo bias worth
                // the name.
                let (gx, gy, gz) = GRADIENTS_3D[(((hash >> 32) * 12) >> 32) as usize];
                let ramp = gx * (fx - (i128::from(dx) << 16))
                    + gy * (fy - (i128::from(dy) << 16))
                    + gz * (fz - (i128::from(dz) << 16));
                total += ramp * weight_x * weight_y * weight_z;
            }
        }
    }
    finish(total, 48)
}

/// The settings of a fractal sum: how many layers, and how each relates to
/// the one before.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Fractal {
    /// How many layers to sum. Each costs one noise sample; eight is plenty.
    pub octaves: u32,
    /// How much finer each layer is than the last: 2 doubles the frequency.
    pub lacunarity: Fixed,
    /// How much fainter each layer is than the last: ½ halves the amplitude.
    pub gain: Fixed,
}

impl Default for Fractal {
    /// Five octaves, each twice as fine and half as strong.
    fn default() -> Self {
        Self {
            octaves: 5,
            lacunarity: Fixed::TWO,
            gain: Fixed::HALF,
        }
    }
}

/// Octaves of `sample(seed, frequency)` summed with falling amplitude and
/// divided by the most they could add up to.
fn fractal_sum(fractal: &Fractal, mut sample: impl FnMut(u64, Fixed) -> Fixed, seed: u64) -> Fixed {
    let (mut total, mut reach) = (Fixed::ZERO, Fixed::ZERO);
    let (mut frequency, mut amplitude) = (Fixed::ONE, Fixed::ONE);
    for octave in 0..fractal.octaves.min(32) {
        // Each octave gets its own seed, so the layers do not line up.
        total += sample(seed.wrapping_add(u64::from(octave)), frequency) * amplitude;
        reach += amplitude.abs();
        frequency *= fractal.lacunarity;
        amplitude *= fractal.gain;
    }
    // Divided by the most the layers could add up to, so the result stays in
    // [-1, 1] whatever the settings.
    total.div_or(reach, Fixed::ZERO)
}

/// Fractal noise in two dimensions: octaves of [`gradient2`] summed and
/// normalised to `[-1, 1]`.
#[must_use]
pub fn fbm2(seed: u64, p: Vec2, fractal: &Fractal) -> Fixed {
    fractal_sum(
        fractal,
        |octave_seed, frequency| gradient2(octave_seed, p * frequency),
        seed,
    )
}

/// Fractal noise in three dimensions: octaves of [`gradient3`] summed and
/// normalised to `[-1, 1]`.
#[must_use]
pub fn fbm3(seed: u64, p: Vec3, fractal: &Fractal) -> Fixed {
    fractal_sum(
        fractal,
        |octave_seed, frequency| gradient3(octave_seed, p * frequency),
        seed,
    )
}

#[cfg(test)]
mod tests {
    use super::{Fractal, cell_hash, fbm2, fbm3, gradient2, gradient3, value2, value3};
    use crate::{Fixed, Vec2, Vec3};

    /// A walk across several cells in steps that land on, beside and between
    /// lattice lines.
    fn walk() -> impl Iterator<Item = (Vec2, Vec3)> {
        (0..4000i64).map(|step| {
            let (x, y, z) = (step * 997 - 1_900_000, step * 613 + 77, step * -431);
            (
                Vec2::new(Fixed::from_bits(x), Fixed::from_bits(y)),
                Vec3::new(
                    Fixed::from_bits(x),
                    Fixed::from_bits(y),
                    Fixed::from_bits(z),
                ),
            )
        })
    }

    #[test]
    fn noise_stays_in_range_uses_it_and_is_smooth() {
        type Kind = fn(u64, Vec2, Vec3) -> Fixed;
        let kinds: [(&str, Kind); 4] = [
            ("value2", |seed, flat, _| value2(seed, flat)),
            ("value3", |seed, _, solid| value3(seed, solid)),
            ("gradient2", |seed, flat, _| gradient2(seed, flat)),
            ("gradient3", |seed, _, solid| gradient3(seed, solid)),
        ];
        for (name, kind) in kinds {
            let (mut low, mut high, mut previous) = (Fixed::MAX, Fixed::MIN, None::<Fixed>);
            let mut total = 0i64;
            for (flat, solid) in walk() {
                let value = kind(7, flat, solid);
                assert!(
                    value >= -Fixed::ONE && value <= Fixed::ONE,
                    "{name} left the range"
                );
                (low, high) = (low.min(value), high.max(value));
                total += value.to_bits();
                // A step of 0.015 across a cell cannot move the result far:
                // no jump at a lattice line.
                if let Some(before) = previous {
                    assert!(
                        (value - before).abs() < Fixed::from_ratio(1, 8),
                        "{name} jumped"
                    );
                }
                previous = Some(value);
            }
            // It is noise, not a constant: it reaches well out both ways and
            // averages near the middle.
            assert!(
                low < Fixed::from_ratio(-2, 5) && high > Fixed::from_ratio(2, 5),
                "{name}: {low:?}..{high:?}"
            );
            assert!(
                (total / 4000).abs() < 13_000,
                "{name} is biased: {}",
                total / 4000
            );
        }
    }

    #[test]
    fn noise_is_a_function_of_its_seed_and_position_and_nothing_else() {
        let p = Vec2::new(Fixed::from_ratio(37, 10), Fixed::from_ratio(-12, 5));
        let q = Vec3::new(p.x, p.y, Fixed::from_ratio(9, 4));
        assert_eq!(gradient2(1, p), gradient2(1, p));
        assert_ne!(gradient2(1, p), gradient2(2, p));
        assert_ne!(value3(1, q), value3(2, q));
        // Gradient noise is zero on the lattice; value noise is the lattice.
        let corner = Vec2::from_ints(5, -3);
        assert_eq!(gradient2(9, corner), Fixed::ZERO);
        assert_eq!(gradient3(9, Vec3::from_ints(5, -3, 2)), Fixed::ZERO);
        assert_ne!(value2(9, corner), value2(9, Vec2::from_ints(6, -3)));
        // The hash separates neighbours and the three axes.
        assert_ne!(cell_hash(0, 1, 0, 0), cell_hash(0, 0, 1, 0));
        assert_ne!(cell_hash(0, 0, 1, 0), cell_hash(0, 0, 0, 1));
        assert_ne!(cell_hash(0, 0, 0, 0), cell_hash(1, 0, 0, 0));

        let fractal = Fractal::default();
        for (flat, solid) in walk().step_by(13) {
            let (a, b) = (fbm2(3, flat, &fractal), fbm3(3, solid, &fractal));
            assert!(a.abs() <= Fixed::ONE && b.abs() <= Fixed::ONE);
        }
        // One octave is the noise itself; none is silence.
        let single = Fractal {
            octaves: 1,
            ..fractal
        };
        assert_eq!(fbm2(3, p, &single), gradient2(3, p));
        assert_eq!(
            fbm2(
                3,
                p,
                &Fractal {
                    octaves: 0,
                    ..fractal
                }
            ),
            Fixed::ZERO
        );
    }
}
