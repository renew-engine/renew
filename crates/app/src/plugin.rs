//! Composition: stages, systems, and the plugins that register them.

use core::any::{TypeId, type_name};

use crate::app::App;
use crate::context::Context;
use crate::error::AppError;
use crate::event::Event;

/// A point in the run at which systems execute.
///
/// A frame runs `First`, `PreUpdate`, then the three fixed stages once
/// per tick the frame owes, then `Update` and `PostUpdate`, then — when
/// there is something to draw into — `PreRender`, `Render`,
/// `PostRender`, and finally `Last`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Stage {
    /// Once, when the context is complete (device and target exist
    /// unless headless), before the game is constructed.
    Startup,
    /// Every frame, before anything else.
    First,
    /// Every frame, before the frame's ticks.
    PreUpdate,
    /// Every tick, before the game's tick.
    FixedPreUpdate,
    /// Every tick. [`crate::Game::fixed_update`] runs here.
    FixedUpdate,
    /// Every tick, after the game's tick.
    FixedPostUpdate,
    /// Every frame, after the frame's ticks. [`crate::Game::update`]
    /// runs here.
    Update,
    /// Every frame, after the game's update.
    PostUpdate,
    /// Every drawn frame, before the game draws.
    PreRender,
    /// Every drawn frame. [`crate::Game::render`] runs here.
    Render,
    /// Every drawn frame, after the game drew: where a renderer submits.
    PostRender,
    /// Every frame, after everything else.
    Last,
    /// Once, after [`crate::Game::shutdown`], while the device is still
    /// alive.
    Shutdown,
}

impl Stage {
    /// How many stages there are.
    pub const COUNT: usize = 13;

    /// Every stage, in the order a run reaches them.
    pub const ALL: [Self; Self::COUNT] = [
        Self::Startup,
        Self::First,
        Self::PreUpdate,
        Self::FixedPreUpdate,
        Self::FixedUpdate,
        Self::FixedPostUpdate,
        Self::Update,
        Self::PostUpdate,
        Self::PreRender,
        Self::Render,
        Self::PostRender,
        Self::Last,
        Self::Shutdown,
    ];

    const fn index(self) -> usize {
        self as usize
    }
}

/// A system: a function of the context that may fail.
pub(crate) type SystemFn = Box<dyn FnMut(&mut Context) -> Result<(), AppError>>;
/// The game's own part of a stage, borrowed for one run of it.
pub(crate) type Hook<'a> = &'a mut dyn FnMut(&mut Context) -> Result<(), AppError>;
/// An event handler: a function of the context and one event.
pub(crate) type HandlerFn = Box<dyn FnMut(&mut Context, &Event)>;
/// A digest source: a pure function of the context.
pub(crate) type DigestFn = Box<dyn Fn(&Context) -> u64>;

pub(crate) struct SystemEntry {
    order: i32,
    name: &'static str,
    run: SystemFn,
}

/// Every registered system and event handler, by stage.
#[derive(Default)]
pub(crate) struct Schedule {
    stages: [Vec<SystemEntry>; Stage::COUNT],
    handlers: Vec<(&'static str, HandlerFn)>,
    digests: Vec<(&'static str, DigestFn)>,
}

impl Schedule {
    pub(crate) fn add(&mut self, stage: Stage, order: i32, name: &'static str, run: SystemFn) {
        if let Some(systems) = self.stages.get_mut(stage.index()) {
            systems.push(SystemEntry { order, name, run });
        }
    }

    pub(crate) fn add_handler(&mut self, name: &'static str, run: HandlerFn) {
        self.handlers.push((name, run));
    }

    pub(crate) fn add_digest(&mut self, name: &'static str, source: DigestFn) {
        self.digests.push((name, source));
    }

    /// The run's digest: the game's own, folded with every registered
    /// source in registration order. With no sources it is the game's
    /// digest unchanged.
    pub(crate) fn digest(&self, ctx: &Context, game: u64) -> u64 {
        if self.digests.is_empty() {
            return game;
        }
        // FNV-1a over each 64-bit digest, little end first.
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut absorb = |value: u64| {
            for byte in value.to_le_bytes() {
                hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
            }
        };
        absorb(game);
        for (_, source) in &self.digests {
            absorb(source(ctx));
        }
        hash
    }

    /// Put every stage in execution order: ascending `order`, ties in
    /// registration order (the sort is stable).
    pub(crate) fn seal(&mut self) {
        for systems in &mut self.stages {
            systems.sort_by_key(|entry| entry.order);
        }
    }

    /// Run a stage. `hook` is the game's own part of it, executed after
    /// the systems ordered below zero and before the rest.
    pub(crate) fn run(
        &mut self,
        stage: Stage,
        ctx: &mut Context,
        hook: Option<Hook<'_>>,
    ) -> Result<(), AppError> {
        let Some(systems) = self.stages.get_mut(stage.index()) else {
            return Ok(());
        };
        let wrap = |system: &'static str, error: AppError| AppError::In {
            stage,
            system,
            source: Box::new(error),
        };
        let split = systems.partition_point(|entry| entry.order < 0);
        let (before, after) = systems.split_at_mut(split);
        // `Shutdown` is where plugins flush, save and close: one that
        // fails — typically because its own start-up never ran — must
        // not cancel the others. Every system runs and the first error
        // is the one returned. Every other stage stops at the first.
        let run_all = stage == Stage::Shutdown;
        let mut first: Option<AppError> = None;
        for entry in before {
            if let Err(error) = (entry.run)(ctx) {
                let error = wrap(entry.name, error);
                if !run_all {
                    return Err(error);
                }
                first.get_or_insert(error);
            }
        }
        if let Some(hook) = hook
            && let Err(error) = hook(ctx)
        {
            let error = wrap("game", error);
            if !run_all {
                return Err(error);
            }
            first.get_or_insert(error);
        }
        for entry in after {
            if let Err(error) = (entry.run)(ctx) {
                let error = wrap(entry.name, error);
                if !run_all {
                    return Err(error);
                }
                first.get_or_insert(error);
            }
        }
        first.map_or(Ok(()), Err)
    }

    /// Hand an event to every handler, in registration order.
    pub(crate) fn dispatch(&mut self, ctx: &mut Context, event: &Event) {
        for (_, handler) in &mut self.handlers {
            handler(ctx, event);
        }
    }

    /// The names of a stage's systems, in execution order (the schedule
    /// must have been sealed).
    pub(crate) fn names(&self, stage: Stage) -> Vec<&'static str> {
        self.stages
            .get(stage.index())
            .map(|systems| systems.iter().map(|entry| entry.name).collect())
            .unwrap_or_default()
    }
}

/// The identity of a plugin type, for declaring dependencies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PluginId {
    id: TypeId,
    name: &'static str,
}

impl PluginId {
    /// The identity of plugin type `P`.
    #[must_use]
    pub fn of<P: Plugin>() -> Self {
        Self {
            id: TypeId::of::<P>(),
            name: type_name::<P>(),
        }
    }

    /// The plugin's Rust type name.
    #[must_use]
    pub fn name(&self) -> &'static str {
        self.name
    }
}

/// A unit of composition: something that registers systems, resources
/// and event handlers on an [`App`].
///
/// Engine subsystems and game code compose the same way. A plugin's
/// `build` typically adds a `Startup` system that creates a service and
/// inserts it as a resource, then systems in the per-frame stages that
/// drive it.
///
/// ```
/// use renew_app::{App, Plugin, Stage};
///
/// struct Counter(u64);
/// struct CountTicks;
///
/// impl Plugin for CountTicks {
///     fn build(&self, app: &mut App) {
///         app.insert_resource(Counter(0));
///         app.add_system(Stage::FixedUpdate, "count ticks", |ctx| {
///             ctx.resources.require_mut::<Counter>()?.0 += 1;
///             Ok(())
///         });
///     }
/// }
/// ```
pub trait Plugin: 'static {
    /// A name for error messages. Defaults to the type's name.
    fn name(&self) -> &'static str {
        type_name::<Self>()
    }

    /// Plugins this one needs. [`App::run`] refuses to start when one is
    /// missing and builds dependencies before their dependents, so a
    /// dependency's systems come first within each stage and order.
    fn dependencies(&self) -> Vec<PluginId> {
        Vec::new()
    }

    /// Register this plugin's systems, resources and handlers.
    fn build(&self, app: &mut App);
}

/// A plugin waiting to be built.
pub(crate) struct Pending {
    pub(crate) id: TypeId,
    pub(crate) name: &'static str,
    pub(crate) dependencies: Vec<PluginId>,
    pub(crate) plugin: Box<dyn ErasedPlugin>,
}

/// [`Plugin::build`] behind a box.
pub(crate) trait ErasedPlugin {
    fn build(&self, app: &mut App);
}

impl<P: Plugin> ErasedPlugin for P {
    fn build(&self, app: &mut App) {
        Plugin::build(self, app);
    }
}

/// Pick the next plugin whose dependencies have all been built: the
/// earliest added one, so the order is the order the application wrote
/// wherever dependencies allow it.
///
/// # Errors
///
/// [`AppError::Plugin`] naming a plugin whose dependency was never
/// added, or one caught in a dependency cycle.
pub(crate) fn next_buildable(pending: &[Pending], built: &[TypeId]) -> Result<usize, AppError> {
    for (index, candidate) in pending.iter().enumerate() {
        if candidate
            .dependencies
            .iter()
            .all(|dependency| built.contains(&dependency.id))
        {
            return Ok(index);
        }
    }
    // Nothing can be built. Either something is simply absent, or the
    // remaining plugins wait on each other.
    for candidate in pending {
        for dependency in &candidate.dependencies {
            let known = built.contains(&dependency.id)
                || pending.iter().any(|other| other.id == dependency.id);
            if !known {
                return Err(AppError::Plugin {
                    plugin: candidate.name,
                    message: format!("needs `{}`, which was never added", dependency.name),
                });
            }
        }
    }
    Err(AppError::Plugin {
        plugin: pending.first().map_or("?", |first| first.name),
        message: "is part of a dependency cycle".to_string(),
    })
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;
    use crate::{App, RunMode};

    #[test]
    fn at_shut_down_a_failing_game_hook_stops_nothing_and_its_error_is_the_one_returned() {
        let mut runner = App::new("schedule")
            .mode(RunMode::Headless)
            .into_runner(|_| Ok(()))
            .unwrap();
        runner.startup().unwrap();
        let ran = Rc::new(RefCell::new(Vec::new()));
        let mut schedule = Schedule::default();
        let note = |name: &'static str, fails: bool| -> SystemFn {
            let ran = Rc::clone(&ran);
            Box::new(move |_| {
                ran.borrow_mut().push(name);
                if fails {
                    Err(AppError::msg(name))
                } else {
                    Ok(())
                }
            })
        };
        schedule.add(Stage::Shutdown, 1, "after", note("after", true));
        schedule.add(Stage::Shutdown, -1, "before", note("before", false));
        schedule.seal();
        let mut game = note("game", true);
        let error = schedule
            .run(Stage::Shutdown, &mut runner.ctx, Some(&mut game))
            .unwrap_err();
        assert!(
            matches!(&error, AppError::In { system: "game", .. }),
            "{error:?}"
        );
        assert_eq!(*ran.borrow(), ["before", "game", "after"]);
    }
}
