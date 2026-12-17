//! The world plugin, headless: seeding, the timestep, ticking and the
//! run's digest.

#![cfg(feature = "world")]

use renew_app::plugins::WorldPlugin;
use renew_app::{App, AppError, RunMode, Stage};
use renew_fixed::Fixed;
use renew_world::{IntoSystemConfig, Schedule, World};

fn headless(ticks: u64) -> App {
    App::new("world").mode(RunMode::Headless).ticks(Some(ticks))
}

/// A fresh world the way the plugin prepares one for `seed` at `rate`.
fn expected(seed: u64, rate: i32) -> u64 {
    let mut world = World::with_seed(seed);
    world.set_delta(Fixed::from_ratio(1, rate));
    world.digest()
}

#[test]
fn the_world_is_seeded_with_the_runs_seed_even_when_the_command_line_says_it_late() {
    let seen = std::rc::Rc::new(std::cell::Cell::new(0));
    let out = seen.clone();
    headless(1)
        .seed(3)
        .plugin(WorldPlugin)
        .args(["--seed=7".to_string()])
        .unwrap()
        .system(Stage::Startup, "look", move |ctx| {
            out.set(ctx.resources.require::<World>()?.digest());
            Ok(())
        })
        .run(())
        .unwrap();
    assert_eq!(seen.get(), expected(7, 60));
    assert_ne!(expected(7, 60), expected(3, 60));
}

#[test]
fn a_world_the_application_made_is_used_as_it_is() {
    let seen = std::rc::Rc::new(std::cell::Cell::new(0));
    let out = seen.clone();
    let report = headless(2)
        .tick_rate(30)
        .resource(World::with_seed(99))
        .resource(Schedule::new())
        .args(["--seed=7".to_string()])
        .unwrap()
        .plugin(WorldPlugin)
        .system(Stage::Startup, "look", move |ctx| {
            out.set(ctx.resources.require::<World>()?.digest());
            Ok(())
        })
        .run(())
        .unwrap();
    assert_eq!(seen.get(), expected(99, 30));
    assert_ne!(
        report.digest, 0,
        "the world's digest is folded into the run's"
    );
}

#[test]
fn a_run_ticks_the_world_once_per_fixed_step_and_reports_its_digest() {
    let run = || {
        headless(5)
            .plugin(WorldPlugin)
            .system(Stage::Shutdown, "check", |ctx| {
                assert_eq!(ctx.resources.require::<World>()?.tick(), 5);
                Ok(())
            })
            .run(())
            .unwrap()
    };
    assert_eq!(run().digest, run().digest);
}

#[test]
fn a_game_that_removed_the_world_leaves_the_tick_with_nothing_to_do() {
    let report = headless(3)
        .plugin(WorldPlugin)
        .system(Stage::Startup, "remove", |ctx| {
            ctx.resources.remove::<World>();
            Ok(())
        })
        .run(())
        .unwrap();
    assert_eq!(report.ticks, 3);
}

fn noop(_: &mut World) {}

#[test]
fn a_schedule_that_cannot_be_ordered_fails_the_run_and_says_why() {
    let mut schedule = Schedule::new();
    schedule.add_system(
        renew_world::Stage::FixedUpdate,
        noop.after("a label nothing answers to"),
    );
    let error = headless(1)
        .resource(schedule)
        .plugin(WorldPlugin)
        .run(())
        .unwrap_err();
    let text = error.to_string();
    assert!(
        matches!(error, AppError::In { .. }) && text.contains("the world's schedule"),
        "{text}"
    );
}

/// Sets the run's seed in its own `build`, after the world was made.
struct Reseed;

impl renew_app::Plugin for Reseed {
    fn name(&self) -> &'static str {
        "Reseed"
    }
    fn build(&self, app: &mut App) {
        app.config_mut().seed = 11;
    }
}

#[test]
fn a_world_made_before_a_plugin_changed_the_seed_is_made_again_with_the_runs() {
    let seen = std::rc::Rc::new(std::cell::Cell::new(0));
    let out = seen.clone();
    headless(1)
        .seed(3)
        .plugin(WorldPlugin)
        .plugin(Reseed)
        .system(Stage::Startup, "look", move |ctx| {
            out.set(ctx.resources.require::<World>()?.digest());
            Ok(())
        })
        .run(())
        .unwrap();
    assert_eq!(seen.get(), expected(11, 60));
}
