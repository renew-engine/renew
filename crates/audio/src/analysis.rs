//! Measuring a buffer: levels, a single-frequency probe, and click
//! detection.
//!
//! Nobody can listen to a test run, so what the engine produces is judged
//! by numbers. These are the same handful of measurements a mixing desk
//! shows, written as plain functions over a slice so that a test, a meter
//! and a tool all read a buffer the same way.

/// Convert decibels to a linear gain (`0 dB` is `1.0`, `-6.02 dB` is `0.5`).
#[must_use]
pub fn db_to_gain(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

/// Convert a linear gain to decibels; gains at or below zero report `-200 dB`.
#[must_use]
pub fn gain_to_db(gain: f32) -> f32 {
    if gain <= 1.0e-10 {
        -200.0
    } else {
        20.0 * gain.log10()
    }
}

/// The largest absolute sample value.
#[must_use]
pub fn peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0.0_f32, |acc, s| acc.max(s.abs()))
}

/// The root-mean-square level; a full-scale sine reads `0.7071`.
#[must_use]
pub fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples.iter().map(|s| f64::from(*s) * f64::from(*s)).sum();
    (sum / samples.len() as f64).sqrt() as f32
}

/// The amplitude of the `frequency` component of `samples` (Goertzel).
///
/// A sine of amplitude `a` at exactly `frequency` reads `a` when the
/// buffer holds a whole number of its periods; otherwise the reading
/// leaks a little, as any single-bin probe does.
#[must_use]
pub fn goertzel(samples: &[f32], sample_rate: f32, frequency: f32) -> f32 {
    // A rate that is not a positive number, or a frequency that is not a
    // number, has no bin (a NaN rate fails `is_finite`).
    if samples.is_empty()
        || sample_rate <= 0.0
        || !sample_rate.is_finite()
        || !frequency.is_finite()
    {
        return 0.0;
    }
    let omega = std::f64::consts::TAU * f64::from(frequency) / f64::from(sample_rate);
    let coeff = 2.0 * omega.cos();
    let (mut s1, mut s2) = (0.0_f64, 0.0_f64);
    for sample in samples {
        let s0 = f64::from(*sample) + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    let power = s1 * s1 + s2 * s2 - coeff * s1 * s2;
    (2.0 * power.max(0.0).sqrt() / samples.len() as f64) as f32
}

/// How many times the signal crosses zero going upwards.
///
/// A steady tone of `f` Hz crosses upwards `f` times a second, which is
/// what makes this a pitch measurement that needs no transform.
#[must_use]
pub fn zero_crossings(samples: &[f32]) -> usize {
    let mut count = 0;
    let mut previous = 0.0_f32;
    let mut seen = false;
    for sample in samples {
        // A sample of exactly zero is neither side: the crossing is
        // counted when the signal arrives on the positive one.
        if seen && previous < 0.0 && *sample > 0.0 {
            count += 1;
        }
        if *sample != 0.0 {
            previous = *sample;
            seen = true;
        }
    }
    count
}

/// The largest jump between neighbouring samples — a click detector: a
/// smooth signal's step is bounded by its slope, a discontinuity's is not.
#[must_use]
pub fn max_step(samples: &[f32]) -> f32 {
    samples
        .windows(2)
        .fold(0.0_f32, |acc, pair| acc.max((pair[1] - pair[0]).abs()))
}

/// The magnitude spectrum of `samples`: a Hann-windowed FFT over the
/// largest power-of-two prefix `n`, returning `n / 2` magnitudes in which
/// bin `k` is the frequency `k * sample_rate / n`. A sine of amplitude
/// `a` centred on a bin reads `a` there. Allocates: for displays and
/// tools, not for the audio thread.
#[must_use]
pub fn spectrum(samples: &[f32]) -> Vec<f32> {
    if samples.len() < 2 {
        return Vec::new();
    }
    let n = 1_usize << samples.len().ilog2();
    let bits = n.trailing_zeros();
    let mut re = vec![0.0_f32; n];
    let mut im = vec![0.0_f32; n];
    // Window, and place each sample at its bit-reversed index.
    for (index, sample) in samples.iter().take(n).enumerate() {
        let window = 0.5 - 0.5 * (std::f32::consts::TAU * index as f32 / n as f32).cos();
        // At least two samples, so `bits` is at least one and the shift
        // stays below the word's width.
        let target = index.reverse_bits() >> (usize::BITS - bits);
        re[target] = sample * window;
    }
    let mut span = 1;
    while span < n {
        let step = -std::f64::consts::PI / span as f64;
        for start in (0..n).step_by(span * 2) {
            for offset in 0..span {
                let (sin, cos) = (step * offset as f64).sin_cos();
                let (wr, wi) = (cos as f32, sin as f32);
                let (a, b) = (start + offset, start + offset + span);
                let (tr, ti) = (re[b] * wr - im[b] * wi, re[b] * wi + im[b] * wr);
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
            }
        }
        span *= 2;
    }
    // Two for the negative frequencies, two for the window's mean of a half.
    let scale = 4.0 / n as f32;
    re.iter()
        .zip(&im)
        .take(n / 2)
        .map(|(r, i)| (r * r + i * i).sqrt() * scale)
        .collect()
}

/// One channel of an interleaved buffer, copied out.
#[must_use]
pub fn channel(interleaved: &[f32], channels: usize, index: usize) -> Vec<f32> {
    if channels == 0 || index >= channels {
        return Vec::new();
    }
    interleaved
        .iter()
        .skip(index)
        .step_by(channels)
        .copied()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sine_reads_its_amplitude_rms_and_pitch() {
        let rate = 48_000.0_f32;
        let tone: Vec<f32> = (0..48_000)
            .map(|n| 0.5 * (std::f32::consts::TAU * 440.0 * n as f32 / rate).sin())
            .collect();
        assert!((peak(&tone) - 0.5).abs() < 1e-3);
        assert!((rms(&tone) - 0.5 / 2.0_f32.sqrt()).abs() < 1e-3);
        assert!((goertzel(&tone, rate, 440.0) - 0.5).abs() < 1e-3);
        assert!(goertzel(&tone, rate, 1000.0) < 1e-3);
        let crossings = zero_crossings(&tone);
        assert!((439..=441).contains(&crossings), "{crossings}");
        // 440 Hz over 4096 points at 48 kHz is bin 37.5: the peak is beside it.
        let bins = spectrum(&tone[..4096]);
        assert_eq!(bins.len(), 2048);
        let loudest = (0..bins.len()).max_by(|a, b| bins[*a].total_cmp(&bins[*b]));
        assert!(matches!(loudest, Some(37 | 38)), "{loudest:?}");
        assert!(bins[38] > 0.3 && bins[38] <= 0.5 && bins[300] < 1e-4);
        // A tone exactly on a bin reads its amplitude.
        let centred: Vec<f32> = (0..1024)
            .map(|n| 0.25 * (std::f32::consts::TAU * 32.0 * n as f32 / 1024.0).sin())
            .collect();
        assert!((spectrum(&centred)[32] - 0.25).abs() < 1e-3);
        assert!((db_to_gain(-6.0206) - 0.5).abs() < 1e-4);
        assert!((gain_to_db(0.5) + 6.0206).abs() < 1e-3);
    }

    #[test]
    fn hostile_buffers_and_arguments_are_answered() {
        let bad = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            0.0,
            -1.0,
            1.0e30,
        ];
        let wild = [f32::NAN, f32::INFINITY, -3.0e38, 0.0, 1.0];
        for buffer in [&[][..], &wild[..1], &wild[..]] {
            let _ = (
                peak(buffer),
                rms(buffer),
                zero_crossings(buffer),
                max_step(buffer),
            );
            let _ = spectrum(buffer);
            for a in bad {
                for b in bad {
                    assert!(goertzel(buffer, a, b).is_finite() || buffer.len() > 1);
                }
                let _ = (db_to_gain(a), gain_to_db(a));
            }
            for channels in [0, 1, 2, 7, usize::MAX] {
                let _ = channel(buffer, channels, 0);
                let _ = channel(buffer, channels, usize::MAX);
            }
        }
        // On clean samples a nonsense rate or frequency reads as nothing.
        let clean = [0.5_f32; 64];
        for a in bad {
            let reading = goertzel(&clean, a, 1000.0);
            if a.is_finite() && a > 0.0 {
                assert!(reading.is_finite(), "rate {a}: {reading}");
            } else {
                assert_eq!(reading, 0.0, "rate {a}");
            }
            assert_eq!(goertzel(&clean, f32::NAN, a), 0.0);
            assert_eq!(goertzel(&clean, 48_000.0, f32::NAN), 0.0);
        }
        assert_eq!(gain_to_db(-1.0), -200.0);
        assert_eq!(spectrum(&[0.25]).len(), 0);
    }
}
