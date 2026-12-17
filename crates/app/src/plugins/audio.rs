//! The sound engine, started on the run's audio output.

use renew_audio::{AudioEngine, EngineConfig, engine};

use crate::app::App;
use crate::context::Context;
use crate::plugin::{Plugin, Stage};

/// Puts a `renew_audio::AudioEngine` in the resources, with its
/// renderer playing on `ctx.audio`, and pumps it once a frame.
///
/// - `Startup` builds the engine for the output's channel count and
///   sample rate and hands its renderer to [`crate::Audio::start`].
/// - `PostUpdate` calls the engine's `update`: streams are fed and
///   finished voices freed, after the game has made the frame's calls.
///
/// The game loads sounds and plays them through the resource:
/// `ctx.resources.require_mut::<AudioEngine>()?.play(sound, &params)`.
///
/// **It is the same engine in every run mode.** A headless or capture
/// run, a muted run and a machine with no sound card play into the null
/// device, which still pulls the renderer — so voices end, events
/// arrive and a headless run exercises the whole sound path, silently.
#[derive(Debug, Clone, Copy, Default)]
pub struct AudioPlugin {
    config: Option<EngineConfig>,
}

impl AudioPlugin {
    /// The engine's default limits.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Limits and options for the engine. Its channel count and sample
    /// rate are replaced by the output's.
    #[must_use]
    pub fn config(mut self, config: EngineConfig) -> Self {
        self.config = Some(config);
        self
    }
}

/// Build an engine for the output as it is now and start it there.
fn start(ctx: &mut Context, wanted: Option<EngineConfig>) -> Result<AudioEngine, crate::AppError> {
    let (channels, sample_rate) = (ctx.audio.channels(), ctx.audio.sample_rate());
    let mut config = wanted.unwrap_or_else(|| {
        let mut config = EngineConfig::new(channels, sample_rate);
        // The run's seed reaches the engine's own randomisation, so
        // `--seed` varies it and a fixed seed repeats it.
        config.seed ^= ctx.seed();
        config
    });
    config.channels = channels;
    config.sample_rate = sample_rate;
    let (audio, mut renderer) = engine(config);
    ctx.audio.start(move |out| renderer.fill(out))?;
    Ok(audio)
}

impl Plugin for AudioPlugin {
    fn name(&self) -> &'static str {
        "AudioPlugin"
    }

    fn build(&self, app: &mut App) {
        let config = self.config;
        app.add_system_at(Stage::Startup, -80, "audio: start", move |ctx| {
            let audio = match start(ctx, config) {
                Ok(audio) => audio,
                Err(error) => {
                    // The device refused the stream and the output has
                    // become the null device: a game without sound is
                    // still a game. Start again there.
                    ctx.warn(&format!("sound is off for this run: {error}"));
                    start(ctx, config)?
                }
            };
            ctx.resources.insert(audio);
            Ok(())
        });
        app.add_system_at(Stage::PostUpdate, 100, "audio: update", |ctx| {
            if let Some(audio) = ctx.resources.get_mut::<AudioEngine>() {
                audio.update();
            }
            Ok(())
        });
    }
}
