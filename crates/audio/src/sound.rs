//! A decoded sound held in memory: interleaved `f32` frames, the rate
//! they were recorded at, and the metadata a file can carry about them.

use crate::resample::resample_offline;

/// A named point inside a sound; playing across it raises an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Marker {
    /// The frame the marker sits on.
    pub frame: u64,
    /// The identifier reported when playback reaches it.
    pub id: u32,
}

/// One frame of any channel count as a left and right sample, by the
/// rules of [`SoundData::to_stereo`]; the channels are in the WAV order.
pub(crate) fn stereo_fold(frame: &[f32]) -> (f32, f32) {
    const HALF_POWER: f32 = std::f32::consts::FRAC_1_SQRT_2;
    match frame {
        [] => (0.0, 0.0),
        [mono] => (*mono, *mono),
        [left, right] => (*left, *right),
        [left, right, centre, lfe, back_left, back_right] => {
            let shared = (centre + lfe) * HALF_POWER;
            (
                left + shared + back_left * HALF_POWER,
                right + shared + back_right * HALF_POWER,
            )
        }
        _ => {
            let mut left = 0.0;
            let mut right = 0.0;
            for (index, sample) in frame.iter().enumerate() {
                if index % 2 == 0 {
                    left += sample;
                } else {
                    right += sample;
                }
            }
            let scale = 2.0 / frame.len() as f32;
            (left * scale, right * scale)
        }
    }
}

/// A decoded sound: interleaved samples in `[-1, 1]`.
#[derive(Debug, Clone, PartialEq)]
pub struct SoundData {
    /// Samples per frame (1 mono, 2 stereo; more are folded down on load).
    pub channels: u16,
    /// Frames per second the samples were recorded at.
    pub sample_rate: u32,
    /// Interleaved samples, `channels` per frame.
    pub samples: Vec<f32>,
    /// The loop region in frames, end exclusive, when the sound defines one.
    pub loop_region: Option<(u64, u64)>,
    /// Markers in ascending frame order.
    pub markers: Vec<Marker>,
}

impl SoundData {
    /// A sound from interleaved samples, with no loop region and no markers.
    #[must_use]
    pub fn new(channels: u16, sample_rate: u32, samples: Vec<f32>) -> Self {
        Self {
            channels,
            sample_rate,
            samples,
            loop_region: None,
            markers: Vec::new(),
        }
    }

    /// The most a conversion to another rate may lengthen a sound.
    pub const MAX_STRETCH: u64 = 16;

    /// Make every sample safe to mix: a NaN becomes silence and anything
    /// beyond ±8 (+18 dBFS) is held there. `AudioEngine::load_sound`
    /// does this to whatever it is given.
    pub fn sanitize(&mut self) {
        crate::num::scrub_block(&mut self.samples, crate::num::SAMPLE_LIMIT);
    }

    /// The number of whole frames.
    #[must_use]
    pub fn frames(&self) -> u64 {
        if self.channels == 0 {
            0
        } else {
            (self.samples.len() / usize::from(self.channels)) as u64
        }
    }

    /// The length in seconds.
    #[must_use]
    pub fn duration(&self) -> f32 {
        if self.sample_rate == 0 {
            0.0
        } else {
            self.frames() as f32 / self.sample_rate as f32
        }
    }

    /// The same sound as one channel: the average of all channels.
    #[must_use]
    pub fn to_mono(&self) -> Self {
        let channels = usize::from(self.channels.max(1));
        let samples = self
            .samples
            .chunks_exact(channels)
            .map(|frame| frame.iter().sum::<f32>() / channels as f32)
            .collect();
        Self {
            channels: 1,
            samples,
            ..self.clone_meta()
        }
    }

    /// The same sound as two channels.
    ///
    /// Mono is duplicated. More than two channels fold down: odd-indexed
    /// channels to the right, even to the left, except that with a 5.1
    /// layout the centre and low-frequency channels go to both sides at
    /// −3 dB and the surrounds at −3 dB to their own side.
    #[must_use]
    pub fn to_stereo(&self) -> Self {
        let channels = usize::from(self.channels.max(1));
        let mut samples = Vec::with_capacity(self.samples.len() / channels * 2);
        for frame in self.samples.chunks_exact(channels) {
            let (left, right) = stereo_fold(frame);
            samples.push(left);
            samples.push(right);
        }
        Self {
            channels: 2,
            samples,
            ..self.clone_meta()
        }
    }

    /// The same sound converted to `sample_rate` with a long windowed
    /// sinc; the loop region and markers move with it. Load-time work.
    ///
    /// Bounded: when either rate is outside 1 kHz..768 kHz, or the
    /// conversion would make the sound more than
    /// [`MAX_STRETCH`](Self::MAX_STRETCH) times longer, the sound is
    /// returned unconverted instead.
    #[must_use]
    pub fn resampled(&self, sample_rate: u32) -> Self {
        let sane = |rate: u32| (1_000..=768_000).contains(&rate);
        if sample_rate == self.sample_rate
            || !sane(sample_rate)
            || !sane(self.sample_rate)
            || u64::from(sample_rate) > u64::from(self.sample_rate) * Self::MAX_STRETCH
        {
            return self.clone();
        }
        let samples = resample_offline(
            &self.samples,
            usize::from(self.channels),
            self.sample_rate,
            sample_rate,
        );
        let scale = f64::from(sample_rate) / f64::from(self.sample_rate);
        let frames = (samples.len() / usize::from(self.channels.max(1))) as u64;
        let map = |frame: u64| ((frame as f64 * scale).round() as u64).min(frames);
        Self {
            channels: self.channels,
            sample_rate,
            samples,
            loop_region: self.loop_region.map(|(start, end)| (map(start), map(end))),
            markers: self
                .markers
                .iter()
                .map(|marker| Marker {
                    frame: map(marker.frame),
                    id: marker.id,
                })
                .collect(),
        }
    }

    fn clone_meta(&self) -> Self {
        Self {
            channels: self.channels,
            sample_rate: self.sample_rate,
            samples: Vec::new(),
            loop_region: self.loop_region,
            markers: self.markers.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folding_and_duplicating_channels() {
        let stereo = SoundData::new(2, 48_000, vec![1.0, 0.0, 0.5, 0.5]);
        assert_eq!(stereo.to_mono().samples, [0.5, 0.5]);
        let mono = SoundData::new(1, 48_000, vec![0.25, -0.25]);
        assert_eq!(mono.to_stereo().samples, [0.25, 0.25, -0.25, -0.25]);
        assert_eq!(mono.frames(), 2);
    }

    #[test]
    fn resampling_moves_the_loop_region_with_the_samples() {
        let mut sound = SoundData::new(1, 24_000, vec![0.0; 2400]);
        sound.loop_region = Some((1200, 2400));
        let converted = sound.resampled(48_000);
        assert_eq!(converted.frames(), 4800);
        assert_eq!(converted.loop_region, Some((2400, 4800)));
    }

    #[test]
    fn resampling_moves_markers_with_the_samples() {
        let mut sound = SoundData::new(1, 24_000, vec![0.0; 2400]);
        sound.markers = vec![Marker { frame: 600, id: 7 }, Marker { frame: 2400, id: 9 }];
        let converted = sound.resampled(48_000);
        assert_eq!(
            converted.markers,
            [Marker { frame: 1200, id: 7 }, Marker { frame: 4800, id: 9 }]
        );
    }

    #[test]
    fn duration_is_frames_over_rate_and_stereo_stays_as_it_is() {
        let sound = SoundData::new(2, 8_000, vec![0.0; 8_000]);
        assert_eq!(sound.duration(), 0.5);
        let stereo = SoundData::new(2, 48_000, vec![0.25, -0.5, 1.0, 0.0]);
        assert_eq!(stereo.to_stereo().samples, stereo.samples);
    }

    #[test]
    fn hostile_shapes_are_answered_within_bounds() {
        // No channels, no rate, samples that are not numbers, a request
        // for an absurd rate: each returns something sane, quickly.
        let mut empty = SoundData::new(0, 0, vec![f32::NAN; 7]);
        assert_eq!(empty.frames(), 0);
        assert_eq!(empty.duration(), 0.0);
        assert_eq!(empty.to_mono().channels, 1);
        assert_eq!(empty.to_stereo().channels, 2);
        empty.sanitize();
        assert!(empty.samples.iter().all(|sample| *sample == 0.0));

        let mut wild = SoundData::new(1, 48_000, vec![f32::INFINITY, -3.0e38, f32::NAN, 0.5]);
        wild.sanitize();
        assert_eq!(wild.samples, [8.0, -8.0, 0.0, 0.5]);

        let sound = SoundData::new(1, 8_000, vec![0.25; 800]);
        for rate in [0, 1, 999, 768_001, u32::MAX] {
            assert_eq!(
                sound.resampled(rate),
                sound,
                "an absurd rate leaves the sound alone"
            );
        }
        let slow = SoundData::new(1, 1_000, vec![0.25; 100]);
        assert_eq!(slow.resampled(48_000), slow, "a 48x stretch is refused");
        assert_eq!(slow.resampled(16_000).frames(), 1_600);
        let many = SoundData::new(9, 48_000, vec![0.5; 90]);
        assert_eq!(many.to_stereo().frames(), 10);
        assert!(
            many.to_stereo()
                .samples
                .iter()
                .all(|sample| sample.is_finite())
        );
    }
}
