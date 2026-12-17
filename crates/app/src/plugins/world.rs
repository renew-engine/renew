//! The gameplay object layer, stepped by the framework.

use renew_fixed::Fixed;
use renew_world::{Schedule, World};

use crate::app::App;
use crate::error::AppError;
use crate::plugin::{Plugin, Stage};

/// Whether the world's timestep has been set for this run, and the seed
/// the plugin built its own world with (`None` for a world the
/// application inserted). A resource, so it travels with the run it
/// describes.
struct WorldStarted {
    started: bool,
    built_with: Option<u64>,
}

/// Puts a `renew_world::World` and its `Schedule` in the resources and
/// runs one tick of the schedule on every fixed step of the framework.
///
/// The game spawns entities, registers components and adds systems to
/// the schedule when it is constructed (`ctx.resources.get2_mut::<World,
/// Schedule>()`). The world's schedule is the simulation, and all of it
/// advances per fixed tick: in the framework's `FixedUpdate` stage, after
/// the game's own hook for that stage, the whole world tick runs —
/// start-up (first tick only), state transitions, every world stage in
/// order, and the end of the tick (events age, the tick counter advances).
/// No world stage runs per rendered frame, so the world's state does not
/// depend on how fixed steps fall into frames; frame-rate code reads the
/// world from the framework's own stages.
///
/// The world is seeded with the run's seed and its timestep is set to
/// `1 / tick_rate` at start-up, before any other start-up system and the
/// game's constructor run, so whatever they build from `world.delta()`
/// counts ticks of this run. Its digest is folded into the
/// run's digest. A world or a schedule the application inserted itself
/// before the run is used as it is.
///
/// ```
/// use renew_app::plugins::WorldPlugin;
/// use renew_app::{App, RunMode, Stage};
/// use renew_world::{Schedule, Stage as WorldStage, World};
///
/// struct Counter(u64);
///
/// let run = || {
///     App::new("world")
///         .mode(RunMode::Headless)
///         .ticks(Some(90))
///         .plugin(WorldPlugin)
///         .system(Stage::Startup, "build the world", |ctx| {
///             let (world, schedule) = ctx.resources.get2_mut::<World, Schedule>().unwrap();
///             world.insert_resource(Counter(0));
///             schedule.add_system(WorldStage::FixedUpdate, |world: &mut World| {
///                 if let Some(mut counter) = world.resource_mut::<Counter>() {
///                     counter.0 += 1;
///                 }
///             });
///             Ok(())
///         })
///         .system(Stage::Shutdown, "check", |ctx| {
///             let world = ctx.resources.require::<World>()?;
///             assert_eq!(world.tick(), 90);
///             assert_eq!(world.resource::<Counter>().map(|counter| counter.0), Some(90));
///             Ok(())
///         })
///         .run(())
///         .unwrap()
/// };
/// assert_eq!(run().digest, run().digest);
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct WorldPlugin;

/// One tick of the world is one tick of the run: `1 / tick_rate`.
fn set_world_delta(ctx: &mut crate::context::Context) {
    let rate = i32::try_from(ctx.time.tick_rate())
        .unwrap_or(i32::MAX)
        .max(1);
    if let Some(world) = ctx.resources.get_mut::<World>() {
        world.set_delta(Fixed::from_ratio(1, rate));
    }
}

impl Plugin for WorldPlugin {
    fn name(&self) -> &'static str {
        "WorldPlugin"
    }

    fn build(&self, app: &mut App) {
        let mut built_with = None;
        if !app.has_resource::<World>() {
            let seed = app.config().seed;
            app.insert_resource(World::with_seed(seed));
            built_with = Some(seed);
        }
        if !app.has_resource::<Schedule>() {
            app.insert_resource(Schedule::new());
        }
        app.insert_resource(WorldStarted {
            started: false,
            built_with,
        });
        // The run's seed is settled only after every plugin is built (the
        // command line has the last word; a replay's trace over that). A
        // world this plugin made with another seed is made again with
        // the run's before any other start-up system — the world is
        // filled at start-up or by the game's constructor, never in
        // `build`, so nothing is lost.
        app.add_system_at(Stage::Startup, i32::MIN, "world: seed", |ctx| {
            let seed = ctx.seed();
            let stale = match ctx.resources.get_mut::<WorldStarted>() {
                Some(started) if started.built_with.is_some_and(|built| built != seed) => {
                    started.built_with = Some(seed);
                    true
                }
                _ => false,
            };
            if stale {
                ctx.resources.insert(World::with_seed(seed));
            }
            // The timestep is set here, before any other start-up system
            // and the game's constructor fill the world: a timer built
            // from `world.delta()` there must count ticks of this run.
            set_world_delta(ctx);
            Ok(())
        });
        app.add_digest("world", |ctx| {
            ctx.resources.get::<World>().map_or(0, World::digest)
        });

        // Once more on the first frame, for a world the game's constructor
        // put in the resources in place of this one (the same value for
        // the world set at start-up).
        app.add_system(Stage::First, "world: timestep", |ctx| {
            let started = ctx
                .resources
                .get_mut::<WorldStarted>()
                .is_some_and(|started| core::mem::replace(&mut started.started, true));
            if !started {
                set_world_delta(ctx);
            }
            Ok(())
        });
        app.add_system(Stage::FixedUpdate, "world: tick", |ctx| {
            let Some((world, schedule)) = ctx.resources.get2_mut::<World, Schedule>() else {
                return Ok(());
            };
            schedule
                .run(world)
                .map_err(|error| AppError::game("running the world's schedule", error))
        });
    }
}
