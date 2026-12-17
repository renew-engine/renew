//! The order systems run in.
//!
//! A [`Schedule`] holds systems — plain functions or closures over
//! `&mut World` — grouped into named [`Stage`]s. Inside a stage, systems run
//! in the order they were added unless `before` / `after` constraints say
//! otherwise; the order is resolved once and is the same on every run. There
//! are no threads: one system runs at a time, start to finish.

use core::any::{Any, type_name};
use core::fmt;

use crate::codec::{DecodeError, Encode, Fnv, Reader, Writer, fnv1a_str};
use crate::world::{RegisterError, World};

/// The stages of a tick, in the order they run.
///
/// **Every stage runs exactly once per tick** (startup: once per world).
/// There is no stage that runs per rendered frame: how many ticks a frame
/// holds is a fact about the machine, and nothing in the simulation may
/// depend on it. The names say what a stage is for, so that systems written
/// apart land in a sensible order; code that follows the frame rate —
/// drawing, interpolation, input sampling — lives outside the schedule and
/// reads the world between ticks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Stage {
    /// Once per world, before its first tick. A world restored from a
    /// snapshot taken after startup is not started again.
    Startup,
    /// Start of the tick: take in this tick's input and commands.
    First,
    /// Before the step: turn input into intent.
    PreUpdate,
    /// The simulation step proper: movement, physics, rules.
    FixedUpdate,
    /// Gameplay that reacts to the step: damage, scoring, spawning.
    Update,
    /// After gameplay: propagate transforms, resolve what gameplay moved.
    PostUpdate,
    /// End of the tick: cleanup, bookkeeping.
    Last,
}

impl Stage {
    /// Every stage, in run order.
    pub const ALL: [Self; 7] = [
        Self::Startup,
        Self::First,
        Self::PreUpdate,
        Self::FixedUpdate,
        Self::Update,
        Self::PostUpdate,
        Self::Last,
    ];

    /// The stage's name, as a profiler shows it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Startup => "startup",
            Self::First => "first",
            Self::PreUpdate => "pre-update",
            Self::FixedUpdate => "fixed-update",
            Self::Update => "update",
            Self::PostUpdate => "post-update",
            Self::Last => "last",
        }
    }

    const fn index(self) -> usize {
        self as usize
    }
}

/// Why a schedule could not run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScheduleError {
    /// The `before` / `after` constraints of a stage contradict each other.
    /// `system` is one of the systems caught in the loop.
    OrderingCycle {
        /// The stage whose constraints loop.
        stage: Stage,
        /// A system that can never be placed.
        system: &'static str,
    },
    /// A `before` / `after` constraint names a label that no system and no
    /// set in the schedule answers to: almost always a misspelling, and one
    /// that would otherwise leave the order silently unconstrained.
    UnknownLabel {
        /// The system (or `set:` followed by the set) carrying the constraint.
        system: &'static str,
        /// The label nothing answers to.
        label: &'static str,
    },
}

impl fmt::Display for ScheduleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OrderingCycle { stage, system } => write!(
                f,
                "the ordering constraints of stage {} loop through system {system}",
                stage.name()
            ),
            Self::UnknownLabel { system, label } => write!(
                f,
                "{system} is ordered against `{label}`, which names no system or set"
            ),
        }
    }
}

impl std::error::Error for ScheduleError {}

type BoxedSystem = Box<dyn FnMut(&mut World)>;
type Condition = Box<dyn Fn(&World) -> bool>;

/// A system plus how it is to be scheduled. Built from any
/// `FnMut(&mut World)` by the [`IntoSystemConfig`] methods.
pub struct SystemConfig {
    name: &'static str,
    run: BoxedSystem,
    before: Vec<&'static str>,
    after: Vec<&'static str>,
    sets: Vec<&'static str>,
    conditions: Vec<Condition>,
}

/// Anything that can be added to a schedule: a function or closure over
/// `&mut World`, optionally dressed with a name, ordering and conditions.
///
/// ```
/// use renew_world::{IntoSystemConfig, Schedule, Stage, World};
///
/// fn input(_: &mut World) {}
/// fn movement(_: &mut World) {}
///
/// let mut schedule = Schedule::new();
/// schedule.add_system(Stage::Update, movement.after("input"));
/// schedule.add_system(Stage::Update, input);
/// assert_eq!(schedule.order(Stage::Update), Ok(vec!["input", "movement"]));
/// ```
pub trait IntoSystemConfig: Sized {
    /// The system with its scheduling so far.
    fn into_config(self) -> SystemConfig;

    /// Give the system a name other systems can order against. A function's
    /// default name is its own (`movement`, without the module path).
    fn named(self, name: &'static str) -> SystemConfig {
        let mut config = self.into_config();
        config.name = name;
        config
    }

    /// Run before the system or set called `label`, when the stage has one.
    fn before(self, label: &'static str) -> SystemConfig {
        let mut config = self.into_config();
        config.before.push(label);
        config
    }

    /// Run after the system or set called `label`, when the stage has one.
    fn after(self, label: &'static str) -> SystemConfig {
        let mut config = self.into_config();
        config.after.push(label);
        config
    }

    /// Put the system in a named set, so others can order against the set and
    /// [`Schedule::configure_set`] can constrain all its members at once.
    fn in_set(self, set: &'static str) -> SystemConfig {
        let mut config = self.into_config();
        config.sets.push(set);
        config
    }

    /// Run only when `condition` holds, checked just before the system would
    /// run. Several conditions must all hold.
    fn run_if(self, condition: impl Fn(&World) -> bool + 'static) -> SystemConfig {
        let mut config = self.into_config();
        config.conditions.push(Box::new(condition));
        config
    }
}

impl IntoSystemConfig for SystemConfig {
    fn into_config(self) -> SystemConfig {
        self
    }
}

impl<F: FnMut(&mut World) + 'static> IntoSystemConfig for F {
    fn into_config(self) -> SystemConfig {
        SystemConfig {
            name: short_name(type_name::<F>()),
            run: Box::new(self),
            before: Vec::new(),
            after: Vec::new(),
            sets: Vec::new(),
            conditions: Vec::new(),
        }
    }
}

/// A function's own name out of its full type name: the last path segment,
/// with any generic arguments dropped (`game::brain::think<Enemy>` is `think`).
fn short_name(full: &'static str) -> &'static str {
    let path = full.split('<').next().unwrap_or(full);
    match path.rsplit("::").next() {
        Some(name) if !name.is_empty() => name,
        _ => full,
    }
}

/// Constraints shared by every member of a system set.
#[derive(Default)]
pub struct SetConfig {
    before: Vec<&'static str>,
    after: Vec<&'static str>,
    conditions: Vec<Condition>,
}

impl SetConfig {
    /// No constraints yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Every member runs before the system or set called `label`.
    #[must_use]
    pub fn before(mut self, label: &'static str) -> Self {
        self.before.push(label);
        self
    }

    /// Every member runs after the system or set called `label`.
    #[must_use]
    pub fn after(mut self, label: &'static str) -> Self {
        self.after.push(label);
        self
    }

    /// Every member runs only when `condition` holds, checked just before
    /// each member would run.
    #[must_use]
    pub fn run_if(mut self, condition: impl Fn(&World) -> bool + 'static) -> Self {
        self.conditions.push(Box::new(condition));
        self
    }
}

/// Told when each system starts and stops: the hook a profiler hangs a clock
/// on. The schedule reads no clock itself.
pub trait SystemProbe {
    /// A system is about to run. `stage` is [`Stage::name`], or `"state"` for
    /// a state's enter and exit systems.
    fn begin(&mut self, stage: &'static str, system: &'static str);
    /// The system returned.
    fn end(&mut self, stage: &'static str, system: &'static str);
}

/// Where a registered system runs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    Stage(Stage),
    /// Run by a state transition rather than by a stage.
    StateHook,
}

struct SystemEntry {
    slot: Slot,
    config: SystemConfig,
    /// Switched off by [`Schedule::set_system_enabled`].
    disabled: bool,
}

/// A game state: one value of a type the game defines, with a queue of
/// requested changes.
///
/// Stored as a described resource by [`Schedule::add_state`], so it is saved,
/// copied, rolled back and digested with the rest of the simulation. Changes
/// are requested with [`World::set_state`] and take effect at the start of
/// the next tick, when the schedule runs the old state's exit systems,
/// applies what they queued, switches, and runs the new state's enter
/// systems.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State<S> {
    current: S,
    queued: Vec<S>,
    /// Whether the enter systems of the initial state have run.
    entered: bool,
}

impl<S: Copy + Eq + 'static> State<S> {
    /// A state machine starting in `initial`.
    #[must_use]
    pub const fn new(initial: S) -> Self {
        Self {
            current: initial,
            queued: Vec::new(),
            entered: false,
        }
    }

    /// The current state.
    #[must_use]
    pub const fn get(&self) -> S {
        self.current
    }

    /// Whether the current state is `state`.
    #[must_use]
    pub fn is(&self, state: S) -> bool {
        self.current == state
    }

    /// Request a change. Requests are honoured in order, one transition each.
    pub fn set(&mut self, next: S) {
        self.queued.push(next);
    }

    /// The changes requested and not yet made, oldest first.
    #[must_use]
    pub fn queued(&self) -> &[S] {
        &self.queued
    }
}

impl<S: Encode> Encode for State<S> {
    fn encode(&self, out: &mut Writer) {
        self.current.encode(out);
        self.queued.encode(out);
        out.bool(self.entered);
    }

    fn decode(input: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            current: S::decode(input)?,
            queued: Vec::decode(input)?,
            entered: input.bool()?,
        })
    }
}

impl World {
    /// The current value of a game state, when the world has one of this type.
    #[must_use]
    pub fn state<S: Copy + Eq + 'static>(&self) -> Option<S> {
        self.resource::<State<S>>().map(|state| state.get())
    }

    /// Request a state change. It happens at the start of the next tick.
    pub fn set_state<S: Copy + Eq + 'static>(&self, next: S) {
        match self.resource_mut::<State<S>>() {
            Some(mut state) => state.set(next),
            None => debug_assert!(false, "no state of type {}", type_name::<S>()),
        }
    }
}

/// The enter and exit systems of one state type.
struct StateHooks<S> {
    on_enter: Vec<(S, usize)>,
    on_exit: Vec<(S, usize)>,
}

trait StateDriver {
    fn as_any_mut(&mut self) -> &mut dyn Any;
    /// Make at most one transition. Returns whether one was made.
    fn step(&mut self, world: &mut World, run: &mut dyn FnMut(&mut World, usize)) -> bool;
}

impl<S: Copy + Eq + 'static> StateDriver for StateHooks<S> {
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn step(&mut self, world: &mut World, run: &mut dyn FnMut(&mut World, usize)) -> bool {
        let Some(state) = world.resource_exclusive::<State<S>>() else {
            return false;
        };
        if !state.entered {
            state.entered = true;
            let current = state.current;
            for &(_, system) in self.on_enter.iter().filter(|(when, _)| *when == current) {
                run(world, system);
            }
            return true;
        }
        if state.queued.is_empty() {
            return false;
        }
        let next = state.queued.remove(0);
        let current = state.current;
        if next == current {
            return true;
        }
        for &(_, system) in self.on_exit.iter().filter(|(when, _)| *when == current) {
            run(world, system);
        }
        // What the exit systems queued is done before the new state's enter
        // systems look at the world.
        world.apply_commands();
        // An exit system may have taken the state away.
        let state = world.resource_exclusive::<State<S>>();
        let _ = state.map(|state| state.current = next);
        for &(_, system) in self.on_enter.iter().filter(|(when, _)| *when == next) {
            run(world, system);
        }
        true
    }
}

/// Systems, the stages they belong to, and the order they run in.
///
/// # What a tick is
///
/// [`Schedule::run`] runs one tick, and a tick is the only unit in which the
/// simulation advances:
///
/// 1. the startup stage, the first time this world is run;
/// 2. queued game-state transitions (exit systems, the switch, enter systems);
/// 3. first, pre-update, fixed-update, update, post-update, last — every
///    stage once, queued commands applied after each;
/// 4. [`World::end_tick`]: the tick counter advances, events age by one
///    tick, and delayed events due on the next tick are delivered.
///
/// [`Schedule::run_frame`] with `n` is `n` ticks and nothing else, so the
/// state after a given number of ticks — and its digest — is the same
/// however those ticks were grouped into rendered frames.
///
/// The world remembers, per system, when it last ran and how far it has read
/// each event channel (that is what `changed()` filters and
/// [`World::events`] go by), stored by the order systems were added here and
/// kept apart per schedule, under a hash of its systems. A world may switch
/// between schedules — play and pause, say — and each one picks up where it
/// left off; besides the running one, the four most recently left are
/// remembered. A schedule the world has not met (a save loaded by a build
/// whose systems changed) starts as if its systems had never run, rather
/// than inherit another system's history.
#[derive(Default)]
pub struct Schedule {
    /// A hash of the systems, in the order they were added. Valid while
    /// `built`.
    signature: u64,
    systems: Vec<SystemEntry>,
    set_configs: Vec<(Stage, &'static str, SetConfig)>,
    /// Per stage, system indices in run order. Valid while `built`.
    orders: [Vec<usize>; 7],
    built: bool,
    states: Vec<Box<dyn StateDriver>>,
    probe: Option<Box<dyn SystemProbe>>,
}

impl Schedule {
    /// An empty schedule.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a system to a stage. It runs after the systems already there
    /// unless a constraint moves it.
    pub fn add_system(&mut self, stage: Stage, system: impl IntoSystemConfig) -> &mut Self {
        self.systems.push(SystemEntry {
            slot: Slot::Stage(stage),
            config: system.into_config(),
            disabled: false,
        });
        self.built = false;
        self
    }

    /// Constrain every system of a stage that is in the named set.
    pub fn configure_set(
        &mut self,
        stage: Stage,
        set: &'static str,
        config: SetConfig,
    ) -> &mut Self {
        self.set_configs.push((stage, set, config));
        self.built = false;
        self
    }

    /// Give the world a game state starting at `initial`, stored as a
    /// described resource named `state:` followed by `name` — so it is part
    /// of snapshots, clones, rollbacks and the digest like the rest of the
    /// simulation. A state of this type the world already holds (restored
    /// from a save, say) keeps its value.
    ///
    /// # Errors
    ///
    /// [`RegisterError::NameTaken`] when another resource holds that name;
    /// the world, and any state of this type it already holds, is unchanged.
    pub fn add_state<S: Copy + Eq + Encode + 'static>(
        &mut self,
        world: &mut World,
        name: &str,
        initial: S,
    ) -> Result<&mut Self, RegisterError> {
        let name = format!("state:{name}");
        // Checked before anything is taken out, so a refusal loses nothing.
        world.claim_name::<State<S>>(&name)?;
        let state = world
            .remove_resource::<State<S>>()
            .unwrap_or_else(|| State::new(initial));
        world.register_resource_as(&name, state)?;
        self.hooks::<S>();
        Ok(self)
    }

    fn hooks<S: Copy + Eq + 'static>(&mut self) -> Option<&mut StateHooks<S>> {
        let found = self
            .states
            .iter_mut()
            .position(|driver| driver.as_any_mut().is::<StateHooks<S>>());
        let index = found.unwrap_or_else(|| {
            self.states.push(Box::new(StateHooks::<S> {
                on_enter: Vec::new(),
                on_exit: Vec::new(),
            }));
            self.states.len() - 1
        });
        self.states.get_mut(index)?.as_any_mut().downcast_mut()
    }

    fn add_hook(&mut self, system: impl IntoSystemConfig) -> usize {
        self.systems.push(SystemEntry {
            slot: Slot::StateHook,
            config: system.into_config(),
            disabled: false,
        });
        self.systems.len() - 1
    }

    /// Run `system` whenever the state becomes `state` — including once at
    /// the start if it is the initial state.
    pub fn on_enter<S: Copy + Eq + 'static>(
        &mut self,
        state: S,
        system: impl IntoSystemConfig,
    ) -> &mut Self {
        let index = self.add_hook(system);
        let _ = self
            .hooks::<S>()
            .map(|hooks| hooks.on_enter.push((state, index)));
        self
    }

    /// Run `system` whenever the state stops being `state`.
    pub fn on_exit<S: Copy + Eq + 'static>(
        &mut self,
        state: S,
        system: impl IntoSystemConfig,
    ) -> &mut Self {
        let index = self.add_hook(system);
        let _ = self
            .hooks::<S>()
            .map(|hooks| hooks.on_exit.push((state, index)));
        self
    }

    /// Switch every system that answers to `label` — a system's name or a
    /// set — off or on, in every stage. A system that is off keeps its place
    /// in the order and simply does not run: for debugging, and for bisecting
    /// which system causes something. Returns how many systems it applied to.
    pub fn set_system_enabled(&mut self, label: &str, enabled: bool) -> usize {
        let mut count = 0;
        for entry in &mut self.systems {
            if Self::answers_to(&entry.config, label) {
                entry.disabled = !enabled;
                count += 1;
            }
        }
        count
    }

    /// Install the per-system timing hook, replacing any previous one.
    pub fn set_probe(&mut self, probe: Box<dyn SystemProbe>) {
        self.probe = Some(probe);
    }

    /// Remove the timing hook and hand it back, to read what it gathered.
    pub fn take_probe(&mut self) -> Option<Box<dyn SystemProbe>> {
        self.probe.take()
    }

    /// The names of a stage's systems in the order they will run.
    ///
    /// # Errors
    ///
    /// [`ScheduleError::OrderingCycle`] when the constraints contradict;
    /// [`ScheduleError::UnknownLabel`] when a `before` / `after` names a
    /// label no system or set in the schedule answers to.
    pub fn order(&mut self, stage: Stage) -> Result<Vec<&'static str>, ScheduleError> {
        self.build()?;
        Ok(self
            .orders
            .get(stage.index())
            .into_iter()
            .flatten()
            .filter_map(|&index| self.systems.get(index))
            .map(|entry| entry.config.name)
            .collect())
    }

    /// Whether `label` names this system: its own name or one of its sets.
    fn answers_to(config: &SystemConfig, label: &str) -> bool {
        config.name == label || config.sets.contains(&label)
    }

    /// The positions in `members` of the systems `label` names, other than
    /// the one at `except`.
    fn answering(
        systems: &[SystemEntry],
        members: &[usize],
        label: &str,
        except: usize,
        out: &mut Vec<usize>,
    ) {
        out.clear();
        for (position, &index) in members.iter().enumerate() {
            let named = systems
                .get(index)
                .is_some_and(|entry| Self::answers_to(&entry.config, label));
            if position != except && named {
                out.push(position);
            }
        }
    }

    /// Refuse a constraint whose label nothing in the schedule answers to.
    /// A label that names something in another stage is accepted: the
    /// stages already order the two.
    fn check_labels(&self) -> Result<(), ScheduleError> {
        let known = |label: &str| {
            self.systems
                .iter()
                .any(|entry| Self::answers_to(&entry.config, label))
                || self.set_configs.iter().any(|(_, set, _)| *set == label)
        };
        for entry in &self.systems {
            let config = &entry.config;
            if let Some(label) = config
                .before
                .iter()
                .chain(&config.after)
                .find(|label| !known(label))
            {
                return Err(ScheduleError::UnknownLabel {
                    system: config.name,
                    label,
                });
            }
        }
        for (_, set, config) in &self.set_configs {
            if let Some(label) = config
                .before
                .iter()
                .chain(&config.after)
                .find(|label| !known(label))
            {
                return Err(ScheduleError::UnknownLabel { system: set, label });
            }
        }
        Ok(())
    }

    /// Resolve every stage's run order. A stable topological sort: among the
    /// systems whose constraints are met, the one added first runs first.
    fn build(&mut self) -> Result<(), ScheduleError> {
        if self.built {
            return Ok(());
        }
        self.check_labels()?;
        self.signature = self.systems.iter().fold(Fnv::OFFSET, |hash, entry| {
            let slot = match entry.slot {
                Slot::Stage(stage) => stage.index() as u64,
                Slot::StateHook => 7,
            };
            let hash = (hash ^ slot).wrapping_mul(Fnv::PRIME);
            (hash ^ fnv1a_str(entry.config.name)).wrapping_mul(Fnv::PRIME)
        });
        // Zero is what a world that has met no schedule carries.
        self.signature = self.signature.max(1);
        for stage in Stage::ALL {
            let members: Vec<usize> = self
                .systems
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.slot == Slot::Stage(stage))
                .map(|(index, _)| index)
                .collect();
            let count = members.len();
            // blockers[i]: positions in `members` that must run before i.
            let mut blockers: Vec<Vec<usize>> = vec![Vec::new(); count];
            for (position, entry) in members
                .iter()
                .filter_map(|&index| self.systems.get(index))
                .enumerate()
            {
                let config = &entry.config;
                let set_configs = self
                    .set_configs
                    .iter()
                    .filter(|(at, set, _)| *at == stage && config.sets.contains(set))
                    .map(|(_, _, set_config)| set_config);
                let after = config
                    .after
                    .iter()
                    .chain(set_configs.clone().flat_map(|set_config| &set_config.after));
                let before = config
                    .before
                    .iter()
                    .chain(set_configs.flat_map(|set_config| &set_config.before));
                let mut edges: Vec<(usize, usize)> = Vec::new();
                let mut matched: Vec<usize> = Vec::new();
                for label in after {
                    Self::answering(&self.systems, &members, label, position, &mut matched);
                    edges.extend(matched.drain(..).map(|other| (other, position)));
                }
                for label in before {
                    Self::answering(&self.systems, &members, label, position, &mut matched);
                    edges.extend(matched.drain(..).map(|other| (position, other)));
                }
                for (first, then) in edges {
                    let _ = blockers.get_mut(then).map(|list| list.push(first));
                }
            }
            let mut placed = vec![false; count];
            let mut order = Vec::with_capacity(count);
            for _ in 0..count {
                let ready = (0..count).find(|&position| {
                    !placed.get(position).copied().unwrap_or(true)
                        && blockers.get(position).is_some_and(|list| {
                            list.iter()
                                .all(|blocker| placed.get(*blocker).copied().unwrap_or(false))
                        })
                });
                let Some(position) = ready else {
                    let stuck = (0..count)
                        .find(|&position| !placed.get(position).copied().unwrap_or(true))
                        .and_then(|position| members.get(position))
                        .and_then(|&index| self.systems.get(index))
                        .map_or("", |entry| entry.config.name);
                    return Err(ScheduleError::OrderingCycle {
                        stage,
                        system: stuck,
                    });
                };
                let _ = placed.get_mut(position).map(|flag| *flag = true);
                order.extend(members.get(position).copied());
            }
            self.orders[stage.index()] = order;
        }
        self.built = true;
        Ok(())
    }

    /// Run one system, bracketed by the probe and the world's change stamps.
    fn run_system(
        systems: &mut [SystemEntry],
        set_configs: &[(Stage, &'static str, SetConfig)],
        probe: &mut Option<Box<dyn SystemProbe>>,
        world: &mut World,
        index: usize,
    ) {
        let _ = systems.get_mut(index).map(|entry| {
            let config = &mut entry.config;
            // Conditions see the stamp this system last ran at, so "an event
            // arrived" or "something changed" mean since then.
            world.begin_system(index);
            let (stage_name, allowed) = match entry.slot {
                Slot::Stage(stage) => (
                    stage.name(),
                    set_configs
                        .iter()
                        .filter(|(at, set, _)| *at == stage && config.sets.contains(set))
                        .flat_map(|(_, _, set_config)| &set_config.conditions)
                        .chain(&config.conditions)
                        .all(|condition| condition(world)),
                ),
                Slot::StateHook => (
                    "state",
                    config.conditions.iter().all(|condition| condition(world)),
                ),
            };
            if !allowed || entry.disabled {
                world.skip_system();
                return;
            }
            if let Some(probe) = probe {
                probe.begin(stage_name, config.name);
            }
            (config.run)(world);
            world.end_system(index);
            world.flush_events();
            if let Some(probe) = probe {
                probe.end(stage_name, config.name);
            }
        });
    }

    fn run_built_stage(&mut self, stage: Stage, world: &mut World) {
        let order = core::mem::take(&mut self.orders[stage.index()]);
        for &index in &order {
            Self::run_system(
                &mut self.systems,
                &self.set_configs,
                &mut self.probe,
                world,
                index,
            );
        }
        self.orders[stage.index()] = order;
        world.apply_commands();
    }

    /// Make every queued state transition: exit systems, their commands,
    /// the switch, enter systems, their commands.
    fn apply_state_transitions(&mut self, world: &mut World) {
        let mut states = core::mem::take(&mut self.states);
        for driver in &mut states {
            // A bound, so two states that request each other from their
            // enter systems cannot hold the tick forever.
            for _ in 0..64 {
                let moved = driver.step(world, &mut |world, index| {
                    Self::run_system(
                        &mut self.systems,
                        &self.set_configs,
                        &mut self.probe,
                        world,
                        index,
                    );
                });
                world.apply_commands();
                if !moved {
                    break;
                }
            }
        }
        self.states = states;
    }

    /// Run one tick: see *What a tick is* on [`Schedule`].
    ///
    /// # Errors
    ///
    /// [`ScheduleError`] when the ordering constraints contradict each other
    /// or name a label nothing answers to; nothing has run.
    pub fn run(&mut self, world: &mut World) -> Result<(), ScheduleError> {
        self.build()?;
        world.adopt_schedule(self.signature);
        if !world.started {
            world.started = true;
            self.run_built_stage(Stage::Startup, world);
        }
        self.apply_state_transitions(world);
        for stage in [
            Stage::First,
            Stage::PreUpdate,
            Stage::FixedUpdate,
            Stage::Update,
            Stage::PostUpdate,
            Stage::Last,
        ] {
            self.run_built_stage(stage, world);
        }
        world.end_tick();
        Ok(())
    }

    /// Run `ticks` ticks, one after another: exactly `ticks` calls of
    /// [`Schedule::run`]. This is what a frame does with the count a
    /// [`FixedClock`](crate::FixedClock) hands it; a frame that owes no tick
    /// runs nothing, and the world does not change.
    ///
    /// # Errors
    ///
    /// As [`Schedule::run`]; reported before anything has run, also for a
    /// count of zero.
    pub fn run_frame(&mut self, world: &mut World, ticks: u32) -> Result<(), ScheduleError> {
        self.build()?;
        for _ in 0..ticks {
            self.run(world)?;
        }
        Ok(())
    }
}

/// A run condition: the game state of type `S` is `state`.
pub fn in_state<S: Copy + Eq + 'static>(state: S) -> impl Fn(&World) -> bool {
    move |world| world.state::<S>() == Some(state)
}

/// A run condition: a resource of type `R` is stored.
pub fn resource_exists<R: 'static>() -> impl Fn(&World) -> bool {
    |world| world.has_resource::<R>()
}

/// A run condition: the channel for `E` holds an event the system has not
/// been given yet.
pub fn on_event<E: 'static>() -> impl Fn(&World) -> bool {
    |world| world.has_events::<E>()
}

/// A run condition: the world's tick is a multiple of `ticks`. Never when
/// `ticks` is zero.
pub fn every(ticks: u64) -> impl Fn(&World) -> bool {
    move |world| ticks != 0 && world.tick().is_multiple_of(ticks)
}

/// A run condition that holds when `condition` does not.
pub fn not(condition: impl Fn(&World) -> bool) -> impl Fn(&World) -> bool {
    move |world| !condition(world)
}

#[cfg(test)]
mod tests {
    use super::short_name;

    #[test]
    fn a_name_is_the_last_path_segment_without_generics() {
        assert_eq!(short_name("game::brain::think<game::Enemy>"), "think");
        assert_eq!(short_name("movement"), "movement");
    }

    #[test]
    fn a_type_name_with_no_last_segment_stays_whole() {
        assert_eq!(short_name("game::"), "game::");
        assert_eq!(short_name(""), "");
    }
}
