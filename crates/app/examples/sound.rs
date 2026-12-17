//! Sound through the audio engine plugin: a tone every second, and one
//! more whenever Space is pressed.
//!
//! The game builds its sound once from the output's sample rate and
//! plays it through the engine in the resources. The same code runs
//! against a sound card, a muted run and a headless one — the null
//! device still pulls the engine, so voices still finish.
//!
//! ```text
//! cargo run -p renew-app --features audio-engine --example sound
//! cargo run -p renew-app --features audio-engine --example sound -- --volume 0.1
//! cargo run -p renew-app --features audio-engine --example sound -- --headless --ticks 300
//! ```

use renew_app::plugins::AudioPlugin;
use renew_app::{App, AppError, Context, ErrorContext, Game, KeyCode};
use renew_audio::{AudioEngine, AudioEvent, PlayParams, SoundData, SoundHandle};

struct Sound {
    blip: SoundHandle,
    volume: f32,
    /// Voices that have finished: what the run's digest reports.
    finished: u64,
    /// Voices sounding right now.
    sounding: u32,
}

impl Sound {
    fn new(ctx: &mut Context) -> Result<Self, AppError> {
        // An application flag, read by the game: `--volume 0.5`.
        let volume = match ctx.arg_value("--volume") {
            Some(text) => text.parse::<f32>().context("reading --volume")?,
            None => 0.25,
        };
        let rate = ctx.audio.sample_rate();
        // A fifth of a second of a decaying 660 Hz tone.
        let frames = rate / 5;
        #[expect(
            clippy::cast_precision_loss,
            reason = "sample indices within a fifth of a second"
        )]
        let samples = (0..frames)
            .map(|frame| {
                let t = frame as f32 / rate as f32;
                (t * 660.0 * core::f32::consts::TAU).sin() * (1.0 - frame as f32 / frames as f32)
            })
            .collect();
        let blip = ctx
            .resources
            .require_mut::<AudioEngine>()?
            .load_sound(SoundData::new(1, rate, samples))
            .context("loading the tone")?;
        Ok(Self {
            blip,
            volume: volume.clamp(0.0, 1.0),
            finished: 0,
            sounding: 0,
        })
    }
}

impl Game for Sound {
    fn fixed_update(&mut self, ctx: &mut Context) -> Result<(), AppError> {
        // Once a second of simulation, and on Space — per-tick input.
        let on_the_second = ctx
            .time
            .tick()
            .is_multiple_of(u64::from(ctx.time.tick_rate()));
        if on_the_second || ctx.input.key_pressed(KeyCode::Space) {
            let params = PlayParams::new().volume(self.volume);
            let audio = ctx.resources.require_mut::<AudioEngine>()?;
            if audio.play(self.blip, &params).is_some() {
                self.sounding += 1;
            }
        }
        Ok(())
    }

    fn update(&mut self, ctx: &mut Context, _dt: f32) -> Result<(), AppError> {
        if ctx.input.key_pressed(KeyCode::Escape) {
            ctx.quit();
        }
        let audio = ctx.resources.require_mut::<AudioEngine>()?;
        while let Some(event) = audio.poll_event() {
            if matches!(event, AudioEvent::VoiceFinished { .. }) {
                self.finished += 1;
                self.sounding = self.sounding.saturating_sub(1);
            }
        }
        // The window lights up while something is sounding.
        let level = if self.sounding > 0 { 0.12 } else { 0.02 };
        if let Some(gpu) = &mut ctx.gpu {
            gpu.set_clear_color([level, level * 1.4, level * 2.0, 1.0]);
        }
        Ok(())
    }

    fn digest(&self, _ctx: &Context) -> u64 {
        self.finished
    }
}

fn main() -> std::process::ExitCode {
    App::new("sound")
        .title("Sound")
        .size(480, 270)
        .plugin(AudioPlugin::new())
        .main(Sound::new)
}
