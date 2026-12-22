//! The polyphase synthesis filter bank (ISO/IEC 11172-3 clause 2.4.3.2.2
//! and figure 3-A.2): matrixing into V, windowing with D[i], summation.

use core::f64::consts::PI;

use crate::tables_data::SYNTH_WINDOW;

/// Matrixing cosines, computed: `N[i][k] = cos((16 + i)(2k + 1) pi / 64)`.
/// Only rows 0..16 and 33..49 are kept; the others follow by symmetry:
/// `V[32 - i] = -V[i]` (so `V[16] = 0`) and `V[48 + m] = V[48 - m]`.
pub(crate) struct SynthTables {
    rows: [[f32; 32]; 32],
}

impl SynthTables {
    pub(crate) fn new() -> Self {
        let mut rows = [[0.0; 32]; 32];
        for (r, row) in rows.iter_mut().enumerate() {
            let i = if r < 16 { r } else { r + 17 };
            for (k, n) in row.iter_mut().enumerate() {
                *n = (((16 + i) * (2 * k + 1)) as f64 * PI / 64.0).cos() as f32;
            }
        }
        Self { rows }
    }
}

/// Per-channel state: the last 16 blocks of 64 V values, stored twice so a
/// window of 1024 values starting anywhere in the first half is contiguous.
pub(crate) struct Synthesis {
    v: Box<[f32]>,
    offset: usize,
}

impl Synthesis {
    pub(crate) fn new() -> Self {
        Self {
            v: vec![0.0; 2048].into_boxed_slice(),
            offset: 0,
        }
    }

    pub(crate) fn reset(&mut self) {
        self.v.fill(0.0);
        self.offset = 0;
    }

    /// Turns 32 subband samples into 32 PCM samples, handing each to `emit`.
    #[inline]
    pub(crate) fn run(
        &mut self,
        tables: &SynthTables,
        subbands: &[f32; 32],
        mut emit: impl FnMut(usize, f32),
    ) {
        self.offset = (self.offset + 1024 - 64) & 1023;
        let mut block = [0.0f32; 64];
        for (r, row) in tables.rows.iter().enumerate() {
            let mut sum = 0.0f32;
            for k in 0..32 {
                sum += row[k] * subbands[k];
            }
            if r < 16 {
                block[r] = sum;
                block[32 - r] = -sum;
            } else {
                let i = r + 17;
                block[i] = sum;
                if i != 48 {
                    block[96 - i] = sum;
                }
            }
        }
        block[16] = 0.0;
        let base = self.offset;
        self.v[base..base + 64].copy_from_slice(&block);
        self.v[base + 1024..base + 1088].copy_from_slice(&block);
        let v = &self.v[base..base + 1024];
        for j in 0..32 {
            let mut sum = 0.0f32;
            for m in 0..8 {
                sum += SYNTH_WINDOW[j + 64 * m] * v[128 * m + j];
                sum += SYNTH_WINDOW[j + 64 * m + 32] * v[128 * m + 96 + j];
            }
            emit(j, sum);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_has_the_standard_symmetries() {
        let d = &SYNTH_WINDOW;
        assert_eq!(d[0], 0.0);
        // D[i] = -D[512 - i] for i in 1..256, except every 64th coefficient
        // (i = 64 m), which mirrors without the sign change.
        for i in 1..256 {
            if i % 64 == 0 {
                assert_eq!(d[i], d[512 - i], "D[{i}] = D[{}]", 512 - i);
            } else {
                assert_eq!(d[i], -d[512 - i], "D[{i}] = -D[{}]", 512 - i);
            }
        }
        // The window peaks in the middle.
        let peak = d.iter().fold(0.0f32, |m, &x| m.max(x.abs()));
        assert_eq!(peak, d[256].abs());
    }

    #[test]
    fn matrixing_symmetries_hold() {
        let n = |i: usize, k: usize| (((16 + i) * (2 * k + 1)) as f64 * PI / 64.0).cos();
        for k in 0..32 {
            assert!(n(16, k).abs() < 1e-12);
            for i in 0..16 {
                assert!((n(32 - i, k) + n(i, k)).abs() < 1e-12);
            }
            for m in 1..16 {
                assert!((n(48 + m, k) - n(48 - m, k)).abs() < 1e-12);
            }
        }
    }

    #[test]
    fn dc_in_subband_zero_becomes_a_constant() {
        let tables = SynthTables::new();
        let mut s = Synthesis::new();
        let mut input = [0.0f32; 32];
        input[0] = 1.0;
        let mut last = [0.0f32; 32];
        for _ in 0..40 {
            s.run(&tables, &input, |j, x| last[j] = x);
        }
        let mean = last.iter().sum::<f32>() / 32.0;
        for &x in &last {
            assert!(
                (x - mean).abs() < 1e-3 * mean.abs().max(1e-3),
                "flat output, got {last:?}"
            );
        }
        assert!(mean.abs() > 0.01, "DC passes the filter bank");
    }
}
