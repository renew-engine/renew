//! The sound engine plugin, headless: the null device pulls the engine,
//! so a voice ends and says so — on the same frame in every run.

use renew_app::plugins::AudioPlugin;
use renew_app::{App, AppError, Context, ErrorContext, Game, RunMode};
use renew_audio::{AudioEngine, AudioEvent, PlayParams, SoundData};

/// Plays a tenth of a second of tone when it starts and notes the frame
/// its voice finished on.
struct Beeper {
    finished_on: Option<u64>,
}

impl Beeper {
    fn new(ctx: &mut Context) -> Result<Self, AppError> {
        assert!(
            ctx.audio.is_null(),
            "a headless run plays into the null device"
        );
        let rate = ctx.audio.sample_rate();
        let samples = (0..rate / 10)
            .map(|frame| if (frame / 50) % 2 == 0 { 0.25 } else { -0.25 })
            .collect();
        let audio = ctx.resources.require_mut::<AudioEngine>()?;
        let tone = audio
            .load_sound(SoundData::new(1, rate, samples))
            .context("loading the tone")?;
        audio
            .play(tone, &PlayParams::new())
            .context("playing the tone")?;
        Ok(Self { finished_on: None })
    }
}

impl Game for Beeper {
    fn update(&mut self, ctx: &mut Context, _dt: f32) -> Result<(), AppError> {
        let frame = ctx.time.frame();
        let audio = ctx.resources.require_mut::<AudioEngine>()?;
        while let Some(event) = audio.poll_event() {
            if matches!(event, AudioEvent::VoiceFinished { .. }) && self.finished_on.is_none() {
                self.finished_on = Some(frame);
            }
        }
        Ok(())
    }
    fn digest(&self, _ctx: &Context) -> u64 {
        self.finished_on.unwrap_or(u64::MAX)
    }
}

#[test]
fn a_voice_finishes_in_a_headless_run_and_on_the_same_frame_each_time() {
    let run = || {
        App::new("beeper")
            .mode(RunMode::Headless)
            .ticks(Some(60))
            .plugin(AudioPlugin::new())
            .run_with(Beeper::new)
            .unwrap()
    };
    let first = run();
    assert_ne!(first.digest, u64::MAX, "the voice finished");
    // A tenth of a second is six ticks at 60 Hz; the engine works in
    // blocks and reports on the next update, so a few frames later.
    assert!(
        (6..=12).contains(&first.digest),
        "finished on frame {}",
        first.digest
    );
    assert_eq!(run().digest, first.digest);
}

#[test]
fn the_engine_takes_the_outputs_shape_whatever_the_configuration_says() {
    struct Check;
    impl Game for Check {}
    let seen = std::rc::Rc::new(std::cell::Cell::new((0, 0)));
    let out = seen.clone();
    App::new("shaped")
        .mode(RunMode::Headless)
        .ticks(Some(2))
        .plugin(AudioPlugin::new().config(renew_audio::EngineConfig::new(6, 22_050)))
        .system(renew_app::Stage::Startup, "look", move |ctx| {
            out.set((ctx.audio.channels(), ctx.audio.sample_rate()));
            assert!(ctx.audio.started(), "the engine's source is installed");
            Ok(())
        })
        .run(Check)
        .unwrap();
    assert_eq!(seen.get(), (2, 48_000));
}

#[test]
fn a_game_that_removed_the_engine_runs_on_in_silence() {
    let report = App::new("unplugged")
        .mode(RunMode::Headless)
        .ticks(Some(4))
        .plugin(AudioPlugin::new())
        .run_with(|ctx| {
            ctx.resources.remove::<AudioEngine>();
            Ok(())
        })
        .unwrap();
    assert_eq!(report.ticks, 4);
}
