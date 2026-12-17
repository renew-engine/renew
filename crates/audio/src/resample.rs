//! Sample-rate conversion: a windowed-sinc interpolator for playing
//! voices at any pitch, and a higher-order one for converting a whole
//! sound once at load.
//!
//! A voice reads its source through a small history buffer and
//! interpolates with a polyphase Kaiser-windowed sinc. Playing faster than
//! the source rate folds frequencies above the output's Nyquist back into
//! the audible band, so the kernel's cut-off drops (and its length grows)
//! with the ratio: the tables come in bands, picked per block. A voice at
//! exactly the source rate skips interpolation and copies.

use crate::num::Limit;

/// Interpolation phases between two source frames (linearly blended).
const PHASES: usize = 64;
/// Source frames kept behind the read position: the widest half-kernel.
pub(crate) const HISTORY: usize = 64;
/// The kernel lengths the interpolation loop is specialised for.
const KERNEL_TAPS: [usize; 7] = [16, 24, 32, 48, 64, 96, 128];
/// The fastest a voice may read its source, in source frames per output frame.
pub(crate) const MAX_RATIO: f64 = 8.0;
/// Kernels per octave of read ratio above 1.
const BANDS_PER_OCTAVE: usize = 6;
/// The slowest a voice may read its source.
pub(crate) const MIN_RATIO: f64 = 1.0 / 64.0;

fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    let half = x * 0.5;
    for k in 1..32 {
        term *= (half / f64::from(k)) * (half / f64::from(k));
        sum += term;
        if term < sum * 1.0e-12 {
            break;
        }
    }
    sum
}

/// A polyphase table: `phases + 1` rows of `taps` coefficients, row `p`
/// interpolating at fraction `p / phases` past the centre frame. `cutoff`
/// is in cycles per source frame (0.5 is Nyquist).
fn kaiser_sinc_table(taps: usize, phases: usize, cutoff: f64, beta: f64) -> Vec<f32> {
    let half = (taps / 2) as f64;
    let norm = bessel_i0(beta);
    let mut table = Vec::with_capacity((phases + 1) * taps);
    let mut row = vec![0.0_f64; taps];
    for phase in 0..=phases {
        let frac = phase as f64 / phases as f64;
        let mut sum = 0.0;
        for (tap, value) in row.iter_mut().enumerate() {
            let x = tap as f64 - (half - 1.0) - frac;
            let window_arg = (x / half).limit(-1.0, 1.0);
            let window = bessel_i0(beta * (1.0 - window_arg * window_arg).max(0.0).sqrt()) / norm;
            let t = 2.0 * cutoff * x;
            let sinc = if t.abs() < 1.0e-9 {
                1.0
            } else {
                (std::f64::consts::PI * t).sin() / (std::f64::consts::PI * t)
            };
            *value = 2.0 * cutoff * sinc * window;
            sum += *value;
        }
        let scale = if sum.abs() > 1.0e-12 { 1.0 / sum } else { 1.0 };
        table.extend(row.iter().map(|value| (*value * scale) as f32));
    }
    table
}

struct Band {
    max_ratio: f64,
    taps: usize,
    table: Vec<f32>,
}

/// The interpolation kernels a renderer builds once and every voice shares.
pub(crate) struct SincTables {
    bands: Vec<Band>,
}

impl SincTables {
    pub(crate) fn new() -> Self {
        // One kernel for reading at or below the source rate, then one
        // every sixth of an octave up to the fastest ratio. Each is cut
        // for the top of its own band, so the pass-band a voice keeps
        // never differs from the ideal by more than that sixth — a pitch
        // drifting across 1.0 does not change brightness in a step.
        let mut bands = Vec::with_capacity(BANDS_PER_OCTAVE * 3 + 1);
        for step in 0..=BANDS_PER_OCTAVE * 3 {
            let max_ratio = 2.0_f64
                .powf(step as f64 / BANDS_PER_OCTAVE as f64)
                .min(MAX_RATIO);
            // Longer kernels for narrower pass-bands, from the lengths
            // the interpolation loop is specialised for. A Kaiser kernel's
            // transition band is a fixed number of source cycles over its
            // length, so a kernel at least 16 taps per unit of ratio has
            // the same transition *at the output* at every ratio: what
            // could fold back lands above ~19 kHz (at 48 kHz) whether the
            // voice reads at 1.1x or 7.9x. Only voices above 4x pay for
            // the longer kernels.
            let wanted = 16.0 * max_ratio;
            let taps = KERNEL_TAPS
                .into_iter()
                .find(|taps| *taps as f64 >= wanted - 1.0e-9)
                .unwrap_or(KERNEL_TAPS[KERNEL_TAPS.len() - 1]);
            bands.push(Band {
                max_ratio,
                taps,
                table: kaiser_sinc_table(taps, PHASES, 0.47 / max_ratio, 6.5),
            });
        }
        Self { bands }
    }

    fn band_for(&self, ratio: f64) -> &Band {
        let last = self.bands.len() - 1;
        let index = self
            .bands
            .iter()
            .position(|band| ratio <= band.max_ratio + 1.0e-9)
            .unwrap_or(last);
        &self.bands[index]
    }
}

/// The dot product of `x` with two kernel rows, blended. Fixed-size so
/// the compiler unrolls it into wide multiplies and adds.
#[expect(
    clippy::inline_always,
    reason = "the per-sample kernel of every pitched voice"
)]
#[inline(always)]
fn dot_lerp_n<const N: usize>(x: &[f32; N], t0: &[f32; N], t1: &[f32; N], blend: f32) -> f32 {
    // Four lanes per kernel row, seeded with the first products so no
    // lane starts by adding to zero.
    let mut acc0 = [x[0] * t0[0], x[1] * t0[1], x[2] * t0[2], x[3] * t0[3]];
    let mut acc1 = [x[0] * t1[0], x[1] * t1[1], x[2] * t1[2], x[3] * t1[3]];
    let mut tap = 4;
    while tap + 4 <= N {
        for k in 0..4 {
            acc0[k] += x[tap + k] * t0[tap + k];
            acc1[k] += x[tap + k] * t1[tap + k];
        }
        tap += 4;
    }
    let a = (acc0[0] + acc0[2]) + (acc0[1] + acc0[3]);
    let b = (acc1[0] + acc1[2]) + (acc1[1] + acc1[3]);
    a + (b - a) * blend
}

/// Where one run of interpolation starts and how it moves.
#[derive(Clone, Copy)]
struct Sweep {
    /// Read position in history frames.
    pos: f64,
    /// Source frames per output frame at the first sample.
    ratio: f64,
    /// Change of `ratio` per output frame.
    step: f64,
    /// The read position's whole part must stay below this.
    limit: usize,
}

/// Interpolate up to `out_a.len()` frames with an `N`-tap kernel.
/// Returns the final read position and the frames produced. Generic
/// over the kernel length so each band gets its own unrolled loop.
#[allow(
    clippy::inline_always,
    reason = "one specialised loop per kernel length, chosen once per block"
)]
#[inline(always)]
fn interpolate<const N: usize>(
    fifo_a: &[f32],
    fifo_b: &[f32],
    table: &[f32],
    out_a: &mut [f32],
    out_b: &mut [f32],
    stereo: bool,
    sweep: Sweep,
) -> (f64, usize) {
    // Position and ratio in 32.32 fixed point: the whole part indexes the
    // history, the top bits of the fraction pick the kernel row and the
    // rest blend it with the next row — no float conversions per sample.
    const ONE: f64 = 4_294_967_296.0;
    const PHASE_BITS: u32 = PHASES.trailing_zeros();
    let half = N / 2;
    let mut pos = (sweep.pos * ONE) as u64;
    let mut ratio = (sweep.ratio * ONE) as i64;
    let step = (sweep.step * ONE) as i64;
    let blend_scale = 1.0 / (1_u64 << (32 - PHASE_BITS)) as f32;
    let mut produced = 0;
    for i in 0..out_a.len() {
        let ip = (pos >> 32) as usize;
        if ip >= sweep.limit {
            break;
        }
        let frac = pos as u32;
        let pi = (frac >> (32 - PHASE_BITS)) as usize;
        let blend = (frac << PHASE_BITS >> PHASE_BITS) as f32 * blend_scale;
        let base = (ip + 1).saturating_sub(half);
        let (Some(t0), Some(t1), Some(xa)) = (
            table[pi * N..].first_chunk::<N>(),
            table[(pi + 1) * N..].first_chunk::<N>(),
            fifo_a[base..].first_chunk::<N>(),
        ) else {
            break;
        };
        out_a[i] = dot_lerp_n(xa, t0, t1, blend);
        if stereo && let Some(xb) = fifo_b[base..].first_chunk::<N>() {
            out_b[i] = dot_lerp_n(xb, t0, t1, blend);
        }
        pos = pos.wrapping_add_signed(ratio);
        ratio += step;
        produced += 1;
    }
    (pos as f64 / ONE, produced)
}

/// One voice's reader: a short planar history of its source and a
/// fractional position inside it.
pub(crate) struct Resampler {
    fifo: [Vec<f32>; 2],
    /// Valid frames in the history, zero padding included.
    len: usize,
    /// Read position, in history frames.
    pos: f64,
    /// One past the last real source frame, once the source has ended.
    real_end: usize,
    /// The source has reported its end.
    drained: bool,
}

impl Resampler {
    /// A reader able to produce `block` output frames per call at up to
    /// [`MAX_RATIO`].
    pub(crate) fn new(block: usize) -> Self {
        let capacity = HISTORY * 2 + (block as f64 * MAX_RATIO).ceil() as usize + 8;
        let mut resampler = Self {
            fifo: [vec![0.0; capacity], vec![0.0; capacity]],
            len: 0,
            pos: 0.0,
            real_end: 0,
            drained: false,
        };
        resampler.reset();
        resampler
    }

    /// Source frames pulled into the history but not yet played: how far
    /// the source's cursor is ahead of what has been heard.
    pub(crate) fn unread(&self) -> u64 {
        let end = if self.drained {
            self.real_end
        } else {
            self.len
        };
        end.saturating_sub(self.pos as usize) as u64
    }

    /// Forget everything read so far; the next frame pulled is the first heard.
    pub(crate) fn reset(&mut self) {
        for channel in &mut self.fifo {
            for sample in channel.iter_mut().take(HISTORY) {
                *sample = 0.0;
            }
        }
        self.len = HISTORY;
        self.pos = HISTORY as f64;
        self.real_end = 0;
        self.drained = false;
    }

    /// Fill `out_a` (and `out_b` when `channels` is 2) reading the source
    /// at a ratio moving linearly from `r0` to `r1` source frames per
    /// output frame. `pull(a, b, frames)` supplies source frames and
    /// returns fewer than asked only when the source has ended.
    ///
    /// Returns the frames produced and whether the source is exhausted.
    pub(crate) fn process<F>(
        &mut self,
        tables: &SincTables,
        channels: usize,
        r0: f64,
        r1: f64,
        out_a: &mut [f32],
        out_b: &mut [f32],
        mut pull: F,
    ) -> (usize, bool)
    where
        F: FnMut(&mut [f32], &mut [f32], usize) -> usize,
    {
        let n = out_a.len();
        if n == 0 {
            return (0, false);
        }
        let sane = |ratio: f64| {
            if ratio.is_nan() {
                1.0
            } else {
                ratio.limit(MIN_RATIO, MAX_RATIO)
            }
        };
        let mut r0 = sane(r0);
        let mut r1 = sane(r1);
        // A voice back at its natural rate but sitting between two source
        // frames would interpolate for ever. Slide it onto the frame grid
        // over this block — a fraction of a sample, inaudible — so that
        // the blocks after it are plain copies.
        let fraction = self.pos.fract();
        let settle = r0 == 1.0 && r1 == 1.0 && fraction != 0.0 && n >= 16;
        if settle {
            let shift = if fraction < 0.5 {
                -fraction
            } else {
                1.0 - fraction
            };
            r0 = 1.0 + shift / n as f64;
            r1 = r0;
        }
        let rmax = r0.max(r1);
        let band = tables.band_for(rmax);
        let taps = band.taps;
        let half = taps / 2;
        let capacity = self.fifo[0].len();
        let required = ((self.pos + n as f64 * rmax) as usize + half + 2).min(capacity);
        if self.len < required && !self.drained {
            let need = required - self.len;
            let (first, second) = self.fifo.split_at_mut(1);
            let got = pull(
                &mut first[0][self.len..required],
                &mut second[0][self.len..required],
                need,
            )
            .min(need);
            self.len += got;
            if got < need {
                self.drained = true;
                self.real_end = self.len;
            }
        }
        if self.len < required {
            for channel in &mut self.fifo {
                for sample in &mut channel[self.len..required] {
                    *sample = 0.0;
                }
            }
            self.len = required;
        }

        let stereo = channels >= 2;
        let produced;
        if r0 == 1.0 && r1 == 1.0 && self.pos.fract() == 0.0 {
            let ip = self.pos as usize;
            let available = if self.drained {
                self.real_end.saturating_sub(ip)
            } else {
                n
            };
            let count = n.min(available).min(self.len.saturating_sub(ip));
            out_a[..count].copy_from_slice(&self.fifo[0][ip..ip + count]);
            if stereo {
                out_b[..count].copy_from_slice(&self.fifo[1][ip..ip + count]);
            }
            self.pos += count as f64;
            produced = count;
        } else {
            let step = (r1 - r0) / n as f64;
            let table = &band.table[..];
            // How far the read position may go: to the end of the real
            // frames once the source has ended, and never past what the
            // history holds.
            let limit = if self.drained {
                self.real_end.min(self.len.saturating_sub(half))
            } else {
                self.len.saturating_sub(half)
            };
            let (fifo_a, fifo_b) = (&self.fifo[0][..self.len], &self.fifo[1][..self.len]);
            let sweep = Sweep {
                pos: self.pos,
                ratio: r0,
                step,
                limit,
            };
            (self.pos, produced) = match taps {
                16 => interpolate::<16>(fifo_a, fifo_b, table, out_a, out_b, stereo, sweep),
                24 => interpolate::<24>(fifo_a, fifo_b, table, out_a, out_b, stereo, sweep),
                32 => interpolate::<32>(fifo_a, fifo_b, table, out_a, out_b, stereo, sweep),
                48 => interpolate::<48>(fifo_a, fifo_b, table, out_a, out_b, stereo, sweep),
                64 => interpolate::<64>(fifo_a, fifo_b, table, out_a, out_b, stereo, sweep),
                96 => interpolate::<96>(fifo_a, fifo_b, table, out_a, out_b, stereo, sweep),
                _ => interpolate::<128>(fifo_a, fifo_b, table, out_a, out_b, stereo, sweep),
            };
        }
        if settle && produced == n {
            self.pos = self.pos.round();
        }
        let finished = self.drained && (self.pos as usize) >= self.real_end;

        let drop = (self.pos as usize).saturating_sub(HISTORY).min(self.len);
        if drop > 0 {
            for channel in &mut self.fifo {
                channel.copy_within(drop..self.len, 0);
            }
            self.len -= drop;
            self.pos -= drop as f64;
            self.real_end = self.real_end.saturating_sub(drop);
        }
        (produced, finished)
    }
}

/// Convert interleaved `input` from `from_rate` to `to_rate` with a long
/// windowed sinc. Load-time only: it allocates and is not cheap.
pub(crate) fn resample_offline(
    input: &[f32],
    channels: usize,
    from_rate: u32,
    to_rate: u32,
) -> Vec<f32> {
    if channels == 0 || from_rate == 0 || to_rate == 0 || input.len() < channels {
        return Vec::new();
    }
    if from_rate == to_rate {
        return input.to_vec();
    }
    // Callers bound the stretch; this keeps the function total on its own.
    if u64::from(to_rate) > u64::from(from_rate) * 64 {
        return input.to_vec();
    }
    let frames = input.len() / channels;
    let ratio = f64::from(from_rate) / f64::from(to_rate);
    let taps = if ratio <= 1.0 {
        64
    } else {
        ((64.0 * ratio).ceil() as usize).div_ceil(4).clamp(16, 96) * 4
    };
    let phases = 256;
    let cutoff = 0.5 * (1.0 / ratio).min(1.0) * 0.96;
    let table = kaiser_sinc_table(taps, phases, cutoff, 9.0);
    let half = taps / 2;
    let out_frames = ((frames as f64 / ratio).round() as usize).max(1);
    let mut out = vec![0.0_f32; out_frames * channels];
    for frame in 0..out_frames {
        let pos = frame as f64 * ratio;
        let ip = pos as usize;
        let phase = (pos - ip as f64) * phases as f64;
        let pi = (phase as usize).min(phases - 1);
        let blend = (phase - pi as f64) as f32;
        let t0 = &table[pi * taps..(pi + 1) * taps];
        let t1 = &table[(pi + 1) * taps..(pi + 2) * taps];
        for tap in 0..taps {
            let source = ip as i64 + tap as i64 + 1 - half as i64;
            if source < 0 || source as usize >= frames {
                continue;
            }
            let weight = t0[tap] + (t1[tap] - t0[tap]) * blend;
            let at = source as usize * channels;
            for channel in 0..channels {
                out[frame * channels + channel] += input[at + channel] * weight;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::{goertzel, rms};

    fn sine(rate: f32, freq: f32, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|n| (std::f32::consts::TAU * freq * n as f32 / rate).sin())
            .collect()
    }

    fn run(source: &[f32], ratio: f64, frames: usize) -> Vec<f32> {
        let tables = SincTables::new();
        let mut resampler = Resampler::new(128);
        let mut cursor = 0;
        let mut out = vec![0.0_f32; frames];
        let mut scratch = vec![0.0_f32; 128];
        for block in out.chunks_mut(128) {
            resampler.process(
                &tables,
                1,
                ratio,
                ratio,
                block,
                &mut scratch,
                |a, _b, need| {
                    let take = need.min(source.len() - cursor);
                    a[..take].copy_from_slice(&source[cursor..cursor + take]);
                    cursor += take;
                    take
                },
            );
        }
        out
    }

    #[test]
    fn unread_counts_only_real_source_frames_once_the_source_has_ended() {
        let tables = SincTables::new();
        let mut resampler = Resampler::new(128);
        let source: Vec<f32> = (1..=20).map(|n| n as f32 / 20.0).collect();
        let mut cursor = 0;
        let mut pull = |a: &mut [f32], _b: &mut [f32], need: usize| {
            let take = need.min(source.len() - cursor);
            a[..take].copy_from_slice(&source[cursor..cursor + take]);
            cursor += take;
            take
        };
        let mut out = [0.0_f32; 16];
        let mut spare = [0.0_f32; 16];
        let (produced, exhausted) =
            resampler.process(&tables, 1, 1.0, 1.0, &mut out, &mut spare, &mut pull);
        assert_eq!((produced, exhausted), (16, false));
        assert_eq!(out, source[..16]);
        // Twenty frames came in and sixteen were heard; the padding after
        // the end is not source.
        assert_eq!(resampler.unread(), 4);
        let mut rest = [0.0_f32; 64];
        let mut spare = [0.0_f32; 64];
        let (produced, exhausted) =
            resampler.process(&tables, 1, 1.0, 1.0, &mut rest, &mut spare, &mut pull);
        assert_eq!((produced, exhausted), (4, true));
        assert_eq!(rest[..4], source[16..]);
        assert_eq!(resampler.unread(), 0);
    }

    #[test]
    fn an_empty_request_produces_nothing_and_pulls_nothing() {
        let tables = SincTables::new();
        let mut resampler = Resampler::new(128);
        let mut pulls = 0;
        let mut pull = |_: &mut [f32], _: &mut [f32], _: usize| {
            pulls += 1;
            0
        };
        let result = resampler.process(&tables, 2, 1.5, 1.5, &mut [], &mut [], &mut pull);
        assert_eq!(result, (0, false));
        assert_eq!(resampler.unread(), 0);
        // A real request does pull, and an empty source ends at once.
        let (mut a, mut b) = ([1.0_f32; 8], [1.0_f32; 8]);
        let (_, exhausted) = resampler.process(&tables, 2, 1.5, 1.5, &mut a, &mut b, &mut pull);
        assert!(exhausted);
        assert_eq!(pulls, 1);
    }

    #[test]
    fn offline_conversion_answers_degenerate_requests_without_converting() {
        let input = [0.5_f32, -0.5, 0.25, -0.25];
        assert_eq!(resample_offline(&input, 0, 48_000, 44_100), [] as [f32; 0]);
        assert_eq!(resample_offline(&input, 2, 0, 44_100), [] as [f32; 0]);
        assert_eq!(
            resample_offline(&input[..1], 2, 48_000, 44_100),
            [] as [f32; 0]
        );
        assert_eq!(resample_offline(&input, 2, 48_000, 48_000), input);
        // A stretch beyond sixty-four times is refused, not attempted.
        assert_eq!(resample_offline(&input, 1, 1_000, 65_000), input);
    }

    #[test]
    fn unity_ratio_is_a_copy() {
        let source = sine(48_000.0, 1000.0, 4096);
        let out = run(&source, 1.0, 1024);
        assert_eq!(&out[..], &source[..1024]);
    }

    #[test]
    fn pitching_up_moves_the_tone_and_removes_what_would_alias() {
        // 1 kHz read at 1.5x is 1.5 kHz at full level.
        let source = sine(48_000.0, 1000.0, 48_000);
        let out = run(&source, 1.5, 16_000);
        let level = goertzel(&out[1024..], 48_000.0, 1500.0);
        assert!((level - 1.0).abs() < 0.02, "{level}");
        // 15 kHz read at 2x would land at 30 kHz, which aliases to 18 kHz:
        // the narrowed kernel must have removed it instead.
        let source = sine(48_000.0, 15_000.0, 48_000);
        let out = run(&source, 2.0, 16_000);
        assert!(rms(&out[1024..]) < 0.01, "{}", rms(&out[1024..]));
    }

    #[test]
    fn a_voice_back_at_its_natural_rate_settles_onto_the_frame_grid() {
        let tables = SincTables::new();
        let source = sine(48_000.0, 1000.0, 8192);
        let mut resampler = Resampler::new(128);
        let mut cursor = 0;
        let mut scratch = vec![0.0_f32; 128];
        let mut block = vec![0.0_f32; 128];
        let mut pull = |a: &mut [f32], _b: &mut [f32], need: usize| {
            a[..need].copy_from_slice(&source[cursor..cursor + need]);
            cursor += need;
            need
        };
        // One pitched block leaves the reader between two frames...
        resampler.process(
            &tables,
            1,
            1.003,
            1.003,
            &mut block,
            &mut scratch,
            &mut pull,
        );
        assert!(resampler.pos.fract() != 0.0);
        // ...one block at the natural rate brings it back...
        resampler.process(&tables, 1, 1.0, 1.0, &mut block, &mut scratch, &mut pull);
        assert_eq!(resampler.pos.fract(), 0.0);
        // ...and from then on the output is the source, sample for sample.
        resampler.process(&tables, 1, 1.0, 1.0, &mut block, &mut scratch, &mut pull);
        let at = source
            .windows(128)
            .position(|window| window == &block[..])
            .expect("an exact copy of the source");
        assert!((255..=258).contains(&at), "{at}");
    }

    #[test]
    fn brightness_does_not_step_as_the_ratio_crosses_a_band_edge() {
        // A high tone read just below and just above the source rate —
        // a Doppler shift drifting through 1.0 — and across the next
        // edges up. With one kernel per sixth of an octave the top of
        // the band moves by at most that sixth, not by half.
        let level = |ratio: f64, frequency: f32| {
            let source = sine(48_000.0, frequency, 48_000);
            let out = run(&source, ratio, 16_000);
            goertzel(&out[2048..], 48_000.0, frequency * ratio as f32)
        };
        let below = level(0.98, 14_500.0);
        let above = level(1.02, 14_500.0);
        assert!(below > 0.9, "{below}");
        assert!(
            above > below * 0.84,
            "1.5 dB at most between them: {below} then {above}"
        );
        for (ratio, frequency) in [
            (1.13, 12_000.0),
            (1.5, 9_000.0),
            (2.05, 6_500.0),
            (4.1, 3_200.0),
        ] {
            let just_below = level(ratio * 0.97, frequency);
            let just_above = level(ratio, frequency);
            assert!(
                just_above > just_below * 0.8,
                "ratio {ratio}: {just_below} then {just_above}"
            );
        }
        // Hostile ratios are held, not trusted.
        let source = sine(48_000.0, 1000.0, 48_000);
        for ratio in [f64::NAN, f64::INFINITY, -3.0, 0.0, 1.0e30] {
            assert!(
                run(&source, ratio, 1024)
                    .iter()
                    .all(|sample| sample.is_finite())
            );
        }
    }

    #[test]
    fn near_the_top_of_the_pitch_range_nothing_folds_back_into_the_audible_band() {
        // Each tone lands past the output's Nyquist and would fold back
        // to 16-18 kHz. At every ratio the kernel must have removed it,
        // as it does at the ordinary ratios — not only below 6x.
        for (ratio, frequency) in [(7.9, 3800.0), (7.9, 4000.0), (6.0, 5000.0), (5.0, 6000.0)] {
            let source = sine(48_000.0, frequency, 192_000);
            let out = run(&source, ratio, 16_000);
            let alias = 48_000.0 - frequency * ratio as f32;
            let level = goertzel(&out[2048..], 48_000.0, alias);
            assert!(
                level < 0.003,
                "{frequency} Hz at {ratio}x folds to {alias} Hz at {:.1} dB",
                20.0 * level.log10()
            );
        }
        // What lands inside the band still passes whole.
        for ratio in [4.5, 6.0, 7.9] {
            let source = sine(48_000.0, 1000.0, 192_000);
            let out = run(&source, ratio, 16_000);
            let level = goertzel(&out[2048..], 48_000.0, 1000.0 * ratio as f32);
            assert!((level - 1.0).abs() < 0.02, "{ratio}x: {level}");
        }
    }

    #[test]
    fn offline_conversion_keeps_level_and_pitch() {
        let source = sine(44_100.0, 1000.0, 44_100);
        let out = resample_offline(&source, 1, 44_100, 48_000);
        assert_eq!(out.len(), 48_000);
        let level = goertzel(&out[2400..45_600], 48_000.0, 1000.0);
        assert!((level - 1.0).abs() < 0.01, "{level}");
    }
}
