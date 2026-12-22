//! The inverse modified discrete cosine transform, computed through a
//! complex FFT of a quarter of the block size.
//!
//! For a block of `N` samples and `M = N / 2` coefficients `X`, the
//! output is `y[i] = sum_k X[k] cos(pi / M * (i + 1/2 + M/2) * (k + 1/2))`
//! for `i` in `0..N`. That is the type-IV DCT
//! `u[n] = sum_k X[k] cos(pi / M * (n + 1/2) * (k + 1/2))` unfolded with
//! its odd and even symmetries, and the DCT-IV is a complex FFT of
//! `M / 2` points between two twiddle passes.

use std::f64::consts::PI;

/// Precomputed tables for one block size.
#[derive(Debug, Clone)]
pub(crate) struct Imdct {
    /// Block size `N`.
    n: usize,
    /// `exp(-i pi (k + 1/8) / M)` for `k` in `0..N/4`, as (cos, sin).
    twiddle: Vec<(f32, f32)>,
    /// FFT roots `exp(-2 pi i k / (N/4))` for `k` in `0..N/8`.
    roots: Vec<(f32, f32)>,
    /// Bit-reversal permutation of `0..N/4`.
    reverse: Vec<u32>,
}

/// Scratch memory one transform of the largest size needs.
pub(crate) struct ImdctScratch {
    re: Vec<f32>,
    im: Vec<f32>,
    dct: Vec<f32>,
}

impl ImdctScratch {
    /// Scratch for blocks of up to `n` samples.
    pub(crate) fn new(n: usize) -> Self {
        Self {
            re: vec![0.0; n / 4],
            im: vec![0.0; n / 4],
            dct: vec![0.0; n / 2],
        }
    }
}

impl Imdct {
    /// Tables for blocks of `n` samples; `n` is a power of two of at
    /// least 16.
    pub(crate) fn new(n: usize) -> Self {
        debug_assert!(
            n.is_power_of_two() && n >= 16,
            "block size {n} is not a power of two of at least 16"
        );
        let m = n / 2;
        let l = n / 4;
        let twiddle = (0..l)
            .map(|k| {
                let angle = -PI * (k as f64 + 0.125) / m as f64;
                (angle.cos() as f32, angle.sin() as f32)
            })
            .collect();
        let roots = (0..l / 2)
            .map(|k| {
                let angle = -2.0 * PI * k as f64 / l as f64;
                (angle.cos() as f32, angle.sin() as f32)
            })
            .collect();
        let bits = l.trailing_zeros();
        let reverse = (0..l as u32)
            .map(|i| i.reverse_bits().checked_shr(32 - bits).unwrap_or(0))
            .collect();
        Self {
            n,
            twiddle,
            roots,
            reverse,
        }
    }

    /// Transform the `N/2` coefficients in `input` into `N` samples in
    /// `output`.
    pub(crate) fn inverse(&self, input: &[f32], output: &mut [f32], scratch: &mut ImdctScratch) {
        let n = self.n;
        let m = n / 2;
        let l = n / 4;
        let (Some(input), Some(output)) = (input.get(..m), output.get_mut(..n)) else {
            return;
        };
        let (Some(re), Some(im), Some(u)) = (
            scratch.re.get_mut(..l),
            scratch.im.get_mut(..l),
            scratch.dct.get_mut(..m),
        ) else {
            return;
        };
        // Pre-twiddle: z[p] = (X[2p] + i X[M-1-2p]) exp(-i pi (p + 1/8) / M),
        // written in bit-reversed order for the FFT.
        for p in 0..l {
            let a = input[2 * p];
            let b = input[m - 1 - 2 * p];
            let (c, s) = self.twiddle[p];
            let target = self.reverse[p] as usize;
            re[target] = a * c - b * s;
            im[target] = a * s + b * c;
        }
        fft_in_place(re, im, &self.roots);
        // Post-twiddle: S_j = exp(-i pi (j + 1/8) / M) FFT(z)[j];
        // u[2j] = Re S_j and u[M-1-2j] = -Im S_j.
        for j in 0..l {
            let (c, s) = self.twiddle[j];
            let (x, y) = (re[j], im[j]);
            u[2 * j] = x * c - y * s;
            u[m - 1 - 2 * j] = -(x * s + y * c);
        }
        // Unfold the DCT-IV into the MDCT's N outputs.
        let half = m / 2;
        output[..half].copy_from_slice(&u[half..]);
        for (i, value) in output[half..half + m].iter_mut().enumerate() {
            *value = -u[m - 1 - i];
        }
        for (i, value) in output[half + m..].iter_mut().enumerate() {
            *value = -u[i];
        }
    }
}

/// Radix-2 decimation-in-time FFT of bit-reversed input, in place.
fn fft_in_place(re: &mut [f32], im: &mut [f32], roots: &[(f32, f32)]) {
    let l = re.len();
    let mut size = 2;
    while size <= l {
        let half = size / 2;
        let step = l / size;
        let mut start = 0;
        while start < l {
            for k in 0..half {
                let (c, s) = roots[k * step];
                let a = start + k;
                let b = a + half;
                let tr = re[b] * c - im[b] * s;
                let ti = re[b] * s + im[b] * c;
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
            }
            start += size;
        }
        size *= 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn direct(input: &[f32]) -> Vec<f64> {
        let m = input.len();
        let n = 2 * m;
        (0..n)
            .map(|i| {
                input
                    .iter()
                    .enumerate()
                    .map(|(k, &x)| {
                        f64::from(x)
                            * (PI / m as f64 * (i as f64 + 0.5 + m as f64 / 2.0) * (k as f64 + 0.5))
                                .cos()
                    })
                    .sum()
            })
            .collect()
    }

    #[test]
    fn the_fast_transform_matches_the_definition() {
        for n in [16, 64, 256, 2048] {
            let mut seed = 0x1234_5678_u32;
            let input: Vec<f32> = (0..n / 2)
                .map(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (seed >> 8) as f32 / (1 << 24) as f32 - 0.5
                })
                .collect();
            let imdct = Imdct::new(n);
            let mut scratch = ImdctScratch::new(n);
            let mut output = vec![0.0; n];
            imdct.inverse(&input, &mut output, &mut scratch);
            let expected = direct(&input);
            let worst = output
                .iter()
                .zip(&expected)
                .map(|(&a, &b)| (f64::from(a) - b).abs())
                .fold(0.0, f64::max);
            assert!(worst < 1e-3 * (n as f64).sqrt(), "n {n}: error {worst}");
        }
    }
}

#[test]
fn short_input_output_or_workspace_does_not_replace_the_destination() {
    let plan = Imdct::new(128);
    for (input, output, workspace) in [(63, 128, 128), (64, 127, 128), (64, 128, 64)] {
        let mut values = [7.0; 128];
        plan.inverse(
            &[0.0; 64][..input],
            &mut values[..output],
            &mut ImdctScratch::new(workspace),
        );
        assert_eq!(values, [7.0; 128]);
    }
}
