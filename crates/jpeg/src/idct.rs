//! The inverse DCT: dequantised coefficients to 8-bit or 12-bit samples.
//!
//! The Loeffler–Ligtenberg–Moschytz factorisation in 13-bit fixed point,
//! which is the accuracy reference the format's conformance tests assume.
//! Arithmetic is 64-bit so that no coefficient a file can name — however
//! absurd its quantisation table — can overflow.

const BITS: u32 = 13;
const PASS1: u32 = 2;

const F_0_298: i64 = 2446;
const F_0_390: i64 = 3196;
const F_0_541: i64 = 4433;
const F_0_765: i64 = 6270;
const F_0_899: i64 = 7373;
const F_1_175: i64 = 9633;
const F_1_501: i64 = 12299;
const F_1_847: i64 = 15137;
const F_1_961: i64 = 16069;
const F_2_053: i64 = 16819;
const F_2_562: i64 = 20995;
const F_3_072: i64 = 25172;

/// One eight-point inverse transform; results carry `BITS` fraction bits.
#[inline]
fn eight(v: [i64; 8]) -> [i64; 8] {
    // Even half: a rotation of (2, 6) and a butterfly of (0, 4).
    let shared = (v[2] + v[6]) * F_0_541;
    let rot_a = shared - v[6] * F_1_847;
    let rot_b = shared + v[2] * F_0_765;
    let sum = (v[0] + v[4]) << BITS;
    let diff = (v[0] - v[4]) << BITS;
    let e0 = sum + rot_b;
    let e3 = sum - rot_b;
    let e1 = diff + rot_a;
    let e2 = diff - rot_a;

    // Odd half.
    let (a, b, c, d) = (v[7], v[5], v[3], v[1]);
    let z5 = (a + c + b + d) * F_1_175;
    let z1 = -(a + d) * F_0_899;
    let z2 = -(b + c) * F_2_562;
    let z3 = -(a + c) * F_1_961 + z5;
    let z4 = -(b + d) * F_0_390 + z5;
    let o0 = a * F_0_298 + z1 + z3;
    let o1 = b * F_2_053 + z2 + z4;
    let o2 = c * F_3_072 + z2 + z3;
    let o3 = d * F_1_501 + z1 + z4;

    [
        e0 + o3,
        e1 + o2,
        e2 + o1,
        e3 + o0,
        e3 - o0,
        e2 - o1,
        e1 - o2,
        e0 - o3,
    ]
}

#[inline]
fn descale(value: i64, shift: u32) -> i64 {
    (value + (1 << (shift - 1))) >> shift
}

/// A stored sample: 8 bits in a byte, or 12 bits in a `u16`.
pub(crate) trait Sample: Copy {
    /// The level a zero residue stands for: half the range.
    const CENTRE: i64;
    /// The largest sample.
    const MAX: i64;
    /// A value already within `0..=MAX`, stored.
    fn store(value: i64) -> Self;
    /// The sample as a number.
    fn level(self) -> u32;
}

impl Sample for u8 {
    const CENTRE: i64 = 128;
    const MAX: i64 = 255;

    fn store(value: i64) -> Self {
        value as Self
    }

    fn level(self) -> u32 {
        u32::from(self)
    }
}

impl Sample for u16 {
    const CENTRE: i64 = 2048;
    const MAX: i64 = 4095;

    fn store(value: i64) -> Self {
        value as Self
    }

    fn level(self) -> u32 {
        u32::from(self)
    }
}

#[inline]
fn sample<T: Sample>(value: i64) -> T {
    T::store((value + T::CENTRE).clamp(0, T::MAX))
}

/// Dequantise `coefficients` (natural order) with `quant` and write the
/// 8×8 samples into `out` at `stride`. `out` must hold seven strides plus
/// eight samples; a shorter slice is left partly unwritten rather than
/// panicking.
pub(crate) fn block<T: Sample>(
    coefficients: &[i16; 64],
    quant: &[u16; 64],
    out: &mut [T],
    stride: usize,
) {
    // A block with no AC energy is one flat value, which is most of a
    // smooth picture and all of a truncated progressive one.
    if coefficients[1..].iter().all(|value| *value == 0) {
        let flat: T = sample(descale(i64::from(coefficients[0]) * i64::from(quant[0]), 3));
        for row in 0..8 {
            if let Some(line) = out.get_mut(row * stride..row * stride + 8) {
                line.fill(flat);
            }
        }
        return;
    }

    let mut work = [0i64; 64];
    for column in 0..8 {
        let mut input = [0i64; 8];
        for (row, value) in input.iter_mut().enumerate() {
            let at = row * 8 + column;
            *value = i64::from(coefficients[at]) * i64::from(quant[at]);
        }
        let output = eight(input);
        for (row, value) in output.iter().enumerate() {
            work[row * 8 + column] = descale(*value, BITS - PASS1);
        }
    }
    for row in 0..8 {
        let mut input = [0i64; 8];
        input.copy_from_slice(&work[row * 8..row * 8 + 8]);
        let output = eight(input);
        if let Some(line) = out.get_mut(row * stride..row * stride + 8) {
            for (target, value) in line.iter_mut().zip(output) {
                *target = sample(descale(value, BITS + PASS1 + 3));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::block;

    /// The transform against its definition in floating point.
    #[test]
    fn the_integer_transform_matches_the_definition() {
        let quant = [1u16; 64];
        let mut seed = 0x2545_f491u32;
        for _ in 0..50 {
            let mut coefficients = [0i16; 64];
            for (index, value) in coefficients.iter_mut().enumerate() {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                // Energy falling with frequency, like a real picture.
                let range = 600 / (1 + index as i32);
                *value = ((seed % 2001) as i32 - 1000).clamp(-range, range) as i16;
            }
            let mut got = [0u8; 64];
            block(&coefficients, &quant, &mut got, 8);
            for y in 0..8 {
                for x in 0..8 {
                    let mut sum = 0.0f64;
                    for v in 0..8 {
                        for u in 0..8 {
                            let cu = if u == 0 { 0.5f64.sqrt() } else { 1.0 };
                            let cv = if v == 0 { 0.5f64.sqrt() } else { 1.0 };
                            let basis =
                                (f64::from(2 * x + 1) * f64::from(u) * std::f64::consts::PI / 16.0)
                                    .cos()
                                    * (f64::from(2 * y + 1) * f64::from(v) * std::f64::consts::PI
                                        / 16.0)
                                        .cos();
                            sum += cu * cv * f64::from(coefficients[(v * 8 + u) as usize]) * basis;
                        }
                    }
                    let want = (sum / 4.0 + 128.0).round().clamp(0.0, 255.0);
                    let have = f64::from(got[(y * 8 + x) as usize]);
                    assert!(
                        (want - have).abs() <= 1.0,
                        "sample ({x},{y}) is {have}, the definition says {want}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_flat_block_is_its_dc_value() {
        let mut coefficients = [0i16; 64];
        coefficients[0] = 16;
        let mut got = [0u8; 64];
        block(&coefficients, &[4u16; 64], &mut got, 8);
        assert!(got.iter().all(|value| *value == 128 + 8));
    }
}
