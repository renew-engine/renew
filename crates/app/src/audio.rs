//! The audio output: a real device when the run has one, a null device
//! otherwise.

use crate::error::AppError;

/// The stream shape the null device reports.
const NULL_CHANNELS: u16 = 2;
/// The stream shape the null device reports.
const NULL_SAMPLE_RATE: u32 = 48_000;

/// A source of interleaved samples: what an audio engine hands over.
type Fill = Box<dyn FnMut(&mut [f32]) + Send + 'static>;

/// Where sound goes. Reached as `ctx.audio`.
///
/// A sound engine is built against [`Audio::channels`] and
/// [`Audio::sample_rate`], then started with [`Audio::start`], and from
/// there it is the same code in every run mode.
///
/// **The null device is a device.** A headless or capture run, a muted
/// run, a machine with no sound card and a build without the `audio`
/// feature all get one. It accepts a source and pulls it on the game
/// thread — one frame's worth of samples per frame, discarded — so
/// voices still finish, callbacks still fire, and a headless run
/// exercises the whole sound path deterministically.
pub struct Audio {
    channels: u16,
    sample_rate: u32,
    /// Why this is the null device, when it is.
    null_reason: Option<&'static str>,
    #[cfg(feature = "audio")]
    device: Option<renew_platform::audio::AudioDevice>,
    #[cfg(feature = "audio")]
    output: Option<renew_platform::audio::AudioOutput>,
    /// The null device's source and the buffer it fills.
    null_fill: Option<Fill>,
    scratch: Vec<f32>,
    /// Sample-frame time owed to the null source, in units of
    /// `1 / (sample_rate × 1e9)`, carried so no fraction is lost.
    owed: u128,
}

impl core::fmt::Debug for Audio {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Audio")
            .field("channels", &self.channels)
            .field("sample_rate", &self.sample_rate)
            .field("null_reason", &self.null_reason)
            .finish_non_exhaustive()
    }
}

impl Audio {
    /// The null device.
    pub(crate) fn null(reason: &'static str) -> Self {
        Self {
            channels: NULL_CHANNELS,
            sample_rate: NULL_SAMPLE_RATE,
            null_reason: Some(reason),
            #[cfg(feature = "audio")]
            device: None,
            #[cfg(feature = "audio")]
            output: None,
            null_fill: None,
            scratch: Vec::new(),
            owed: 0,
        }
    }

    /// The system's default output device, or the null device with the
    /// reason logged when the machine has none.
    #[cfg(all(feature = "audio", feature = "window"))]
    pub(crate) fn open() -> Self {
        match renew_platform::audio::AudioDevice::open() {
            Ok(device) => {
                let config = device.config();
                Self {
                    channels: config.channels,
                    sample_rate: config.sample_rate,
                    null_reason: None,
                    device: Some(device),
                    output: None,
                    null_fill: None,
                    scratch: Vec::new(),
                    owed: 0,
                }
            }
            Err(error) => {
                renew_diag::warn!(target: "renew-app", "audio: running silent ({error})");
                Self::null("no audio device")
            }
        }
    }

    /// The system's default output device — which this build does not
    /// carry, so the null device.
    #[cfg(all(not(feature = "audio"), feature = "window"))]
    pub(crate) fn open() -> Self {
        Self::null("built without the `audio` feature")
    }

    /// Whether this is the null device.
    #[must_use]
    pub fn is_null(&self) -> bool {
        self.null_reason.is_some()
    }

    /// Why this is the null device, when it is.
    #[must_use]
    pub fn null_reason(&self) -> Option<&'static str> {
        self.null_reason
    }

    /// Interleaved channels per sample frame.
    #[must_use]
    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// Sample frames per second.
    #[must_use]
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Start the output stream, replacing any earlier source.
    ///
    /// `fill` must write the whole interleaved slice on every call,
    /// silence included. On a real device it runs on the operating
    /// system's audio thread and must not block, allocate or panic; on
    /// the null device it runs on the game thread at the end of each
    /// frame.
    ///
    /// # Errors
    ///
    /// [`AppError::Device`] when the device refuses the stream. The
    /// handle then becomes the null device, with `fill` dropped: a game
    /// that reports the error can carry on in silence.
    pub fn start(&mut self, fill: impl FnMut(&mut [f32]) + Send + 'static) -> Result<(), AppError> {
        self.stop();
        #[cfg(feature = "audio")]
        if self.null_reason.is_none() {
            // A stream consumes its device; a restart opens it again.
            let device = match self.device.take() {
                Some(device) => device,
                None => match renew_platform::audio::AudioDevice::open() {
                    Ok(device) => device,
                    Err(error) => {
                        self.null_reason = Some("the audio device went away");
                        return Err(AppError::device("reopening the audio device", &error));
                    }
                },
            };
            let config = device.config();
            if config.channels != self.channels || config.sample_rate != self.sample_rate {
                self.null_reason = Some("the audio device changed shape");
                return Err(AppError::Device {
                    context: "restarting the audio stream",
                    message: format!(
                        "the device now offers {} channels at {} Hz, not {} at {}",
                        config.channels, config.sample_rate, self.channels, self.sample_rate
                    ),
                });
            }
            return match device.start(fill) {
                Ok(output) => {
                    self.output = Some(output);
                    Ok(())
                }
                Err(error) => {
                    self.null_reason = Some("the audio stream would not start");
                    Err(AppError::device("starting the audio stream", &error))
                }
            };
        }
        self.null_fill = Some(Box::new(fill));
        Ok(())
    }

    /// Stop the stream and drop its source.
    pub fn stop(&mut self) {
        #[cfg(feature = "audio")]
        {
            self.output = None;
        }
        self.null_fill = None;
        self.owed = 0;
    }

    /// Whether a source is installed.
    #[must_use]
    pub fn started(&self) -> bool {
        #[cfg(feature = "audio")]
        if self.output.is_some() {
            return true;
        }
        self.null_fill.is_some()
    }

    /// Whether the stream is still playing as far as it has reported.
    /// The null device is always healthy.
    #[must_use]
    pub fn healthy(&self) -> bool {
        #[cfg(feature = "audio")]
        if let Some(output) = &self.output {
            return output.healthy();
        }
        true
    }

    /// Pull the null device's source for `nanos` of time. A real device
    /// pulls its own, so this does nothing there.
    pub(crate) fn pump_null(&mut self, nanos: u64) {
        const NANOS: u128 = 1_000_000_000;
        let Some(fill) = &mut self.null_fill else {
            return;
        };
        // Whole sample frames owed, with the remainder carried: 48 kHz
        // over a 60 Hz tick is exactly 800, but 44.1 kHz is 735 and a
        // 120 Hz tick of 8 333 333 ns is a fraction — neither may drift.
        self.owed += u128::from(nanos) * u128::from(self.sample_rate);
        let frames = self.owed / NANOS;
        self.owed %= NANOS;
        // A stall is not replayed as sound nobody hears: at most a
        // second per pump.
        let frames = usize::try_from(frames)
            .unwrap_or(usize::MAX)
            .min(self.sample_rate as usize);
        let samples = frames.saturating_mul(usize::from(self.channels));
        if samples == 0 {
            return;
        }
        self.scratch.clear();
        self.scratch.resize(samples, 0.0);
        fill(&mut self.scratch);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn the_null_device_pulls_exactly_the_samples_the_time_owes() {
        let mut audio = Audio::null("test");
        assert!(audio.is_null() && audio.healthy() && !audio.started());
        let pulled = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&pulled);
        audio
            .start(move |out| {
                seen.fetch_add(out.len(), Ordering::Relaxed);
            })
            .unwrap();
        assert!(audio.started());
        // 120 ticks of 8 333 333 ns at 48 kHz stereo: 0.99999996 s, so
        // one sample frame short of 48 000 and never a fraction lost.
        for _ in 0..120 {
            audio.pump_null(8_333_333);
        }
        assert_eq!(pulled.load(Ordering::Relaxed), 47_999 * 2);
        audio.stop();
        audio.pump_null(1_000_000_000);
        assert_eq!(pulled.load(Ordering::Relaxed), 47_999 * 2);
    }

    #[test]
    fn the_null_device_says_why_and_what_shape_it_has() {
        let audio = Audio::null("muted");
        assert_eq!(audio.null_reason(), Some("muted"));
        assert_eq!((audio.channels(), audio.sample_rate()), (2, 48_000));
        let text = format!("{audio:?}");
        assert!(text.contains("muted") && text.contains("48000"), "{text}");
    }

    #[test]
    fn restarting_replaces_the_source_and_a_stalled_pump_is_capped_at_a_second() {
        let mut audio = Audio::null("test");
        let first = Arc::new(AtomicUsize::new(0));
        let second = Arc::new(AtomicUsize::new(0));
        let (a, b) = (Arc::clone(&first), Arc::clone(&second));
        audio
            .start(move |out| {
                a.fetch_add(out.len(), Ordering::Relaxed);
            })
            .unwrap();
        audio.pump_null(500_000_000);
        assert_eq!(first.load(Ordering::Relaxed), 24_000 * 2);
        audio
            .start(move |out| {
                b.fetch_add(out.len(), Ordering::Relaxed);
            })
            .unwrap();
        // A stall of ten seconds is not replayed as ten seconds of sound.
        audio.pump_null(10_000_000_000);
        assert_eq!(first.load(Ordering::Relaxed), 24_000 * 2);
        assert_eq!(second.load(Ordering::Relaxed), 48_000 * 2);
        // Nothing owed, nothing pulled.
        audio.pump_null(0);
        assert_eq!(second.load(Ordering::Relaxed), 48_000 * 2);
    }

    #[cfg(all(not(feature = "audio"), feature = "window"))]
    #[test]
    fn a_build_without_the_audio_feature_opens_the_null_device() {
        let audio = Audio::open();
        assert!(audio.is_null());
        assert_eq!(
            audio.null_reason(),
            Some("built without the `audio` feature")
        );
    }
}
