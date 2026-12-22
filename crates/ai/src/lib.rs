//! Deterministic decision making: behaviour trees, utility selection, state machines, goal planning,
//! environment queries, blackboards, perception and group coordination.
//!
//! # Contract
//!
//! - **Fixed point only.** Scores, curves, distances and costs are [`Fixed`]; nothing here
//!   computes with a float.
//! - **Defined order.** Containers are index-ordered or sorted by id; every tie (equal scores,
//!   equal plan costs, equal threat) is broken by a documented rule, so the same inputs give the
//!   same decisions on every run and every machine.
//! - **Randomness comes in.** Every random choice draws from the [`Rng`] the caller passes in
//!   [`Context`]; nothing here seeds itself.
//! - **Time is the caller's tick.** Cooldowns, timeouts, intervals and memory decay count the
//!   simulation tick the caller supplies ([`Context::tick`]), which must never decrease.
//! - **Definitions are shared, instances are per agent.** A tree, a utility set, a machine or a
//!   planning domain is built once and read by every agent that uses it; each agent owns a small
//!   instance holding its running state. Instances allocate when they are made and not while they
//!   run.
//! - **Digests.** Every piece of per-agent state has `digest()` (FNV-1a over everything that can
//!   change a future decision).
//!
//! The game supplies leaf behaviour through traits: [`Tasks`] (actions and services),
//! [`Conditions`], [`StateHooks`] (state machine hooks), [`Inputs`] (utility inputs),
//! [`PlannerHooks`] (plan costs and goal priorities), [`RayQuery`] (lines of sight for perception)
//! and [`QueryWorld`] (projection, sight, path cost and values for environment queries).

#![deny(clippy::print_stdout, clippy::print_stderr)]
#![deny(clippy::float_arithmetic)]
// Node, key, state and action indices are `u16`/`u32` by contract and the containers holding
// them are bounded where they are built, so narrowing conversions are routine here.
#![allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]

mod blackboard;
mod bt;
mod coord;
mod curve;
mod debug;
mod goap;
mod hsm;
mod perception;
mod query;
mod utility;

use renew_fixed::Fixed;
use renew_rng::Rng;

pub use blackboard::{
    BlackboardSchema, BlackboardType, Blackboards, BoardId, Compare, Condition, GroupId, Key,
    KeyCondition, KeyInfo, KeyPairCondition, MAX_KEYS, Scope, Value, ValueKind,
};
pub use bt::*;
pub use coord::*;
pub use curve::*;
pub use debug::{DebugKind, DebugLine, DebugSnapshot};
pub use goap::*;
pub use hsm::*;
pub use perception::*;
pub use query::*;
pub use utility::*;

/// A game object an agent can perceive, target, or hold a token for.
///
/// The game chooses the encoding: a generational handle packed into 64 bits works well.
/// Collections keyed by entity are sorted by this value, so it also fixes iteration order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EntityId(pub u64);

/// The result of running a task, a node or a plan step.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Status {
    /// Finished and achieved what it set out to do.
    Success,
    /// Finished without achieving it.
    Failure,
    /// Not finished: call again next tick.
    Running,
}

impl Status {
    /// A stable small number for digests and debug output.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            Status::Success => 0,
            Status::Failure => 1,
            Status::Running => 2,
        }
    }
}

/// A game action that a behaviour tree leaf or a plan step runs (see [`Tasks`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TaskId(pub u32);

/// A game condition, answered by [`Conditions::condition`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ConditionId(pub u32);

/// A game service: work done at an interval while a tree branch is active.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ServiceId(pub u32);

/// A game event posted to a state machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EventId(pub u32);

/// A state of a hierarchical state machine: its index in the machine's definition.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StateId(pub u16);

/// What every game callback sees: the blackboards, which agent is deciding, the random stream
/// and the current tick.
pub struct Context<'a> {
    /// Every agent's blackboard (read and write the deciding agent's through [`Context::agent`]).
    pub boards: &'a mut Blackboards,
    /// The deciding agent's blackboard.
    pub agent: BoardId,
    /// The random stream for this agent's decisions.
    pub rng: &'a mut Rng,
    /// The caller's simulation tick. Never decreases between calls.
    pub tick: u64,
}

impl<'a> Context<'a> {
    /// A context for `agent` at `tick`.
    pub fn new(boards: &'a mut Blackboards, agent: BoardId, rng: &'a mut Rng, tick: u64) -> Self {
        Context {
            boards,
            agent,
            rng,
            tick,
        }
    }
}

/// Words of per-call memory a task keeps between ticks (see [`TaskCall::memory`]).
pub const TASK_MEMORY: usize = 2;

/// One invocation of a task: whether it has just started, and memory that lives as long as the run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TaskCall {
    /// True on the first call of a run (the task was just entered).
    pub first: bool,
    /// Zeroed when the run starts and kept until it ends: a target, a timer, a counter.
    pub memory: [i64; TASK_MEMORY],
    /// Which node or plan step is calling: a tree node index, a plan step index, or a state index.
    pub source: u32,
}

/// Game conditions, shared by tree guards, state machine guards and planner preconditions.
pub trait Conditions {
    /// Whether `condition` holds for the deciding agent now. Must not change state that a
    /// digest covers in a way that depends on how often it is asked.
    fn condition(&mut self, condition: ConditionId, ctx: &mut Context<'_>) -> bool;
}

/// The game's actions, run by behaviour tree leaves and plan steps.
pub trait Tasks: Conditions {
    /// Run `task` for one tick. `call.first` is true on the first tick of a run.
    fn run(&mut self, task: TaskId, call: &mut TaskCall, ctx: &mut Context<'_>) -> Status;

    /// `task` was running and has been interrupted (an abort, a timeout, a parallel finishing,
    /// a replan). Release whatever it held.
    fn abort(&mut self, task: TaskId, call: &mut TaskCall, ctx: &mut Context<'_>) {
        let _ = (task, call, ctx);
    }

    /// Periodic work for a behaviour tree service while its branch is active.
    fn service(&mut self, service: ServiceId, ctx: &mut Context<'_>) {
        let _ = (service, ctx);
    }
}

/// Hooks a hierarchical state machine calls. All default to doing nothing.
pub trait StateHooks: Conditions {
    /// `state` became active.
    fn enter(&mut self, state: StateId, ctx: &mut Context<'_>) {
        let _ = (state, ctx);
    }
    /// `state` stopped being active.
    fn exit(&mut self, state: StateId, ctx: &mut Context<'_>) {
        let _ = (state, ctx);
    }
    /// `state` is active this tick (called for every active state, outermost first).
    fn update(&mut self, state: StateId, ctx: &mut Context<'_>) {
        let _ = (state, ctx);
    }
    /// A transition with an action fires, between the exits and the entries.
    fn transition(&mut self, action: TaskId, ctx: &mut Context<'_>) {
        let _ = (action, ctx);
    }
}

/// What can go wrong while building a decision structure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiError {
    /// A blackboard schema holds more than [`MAX_KEYS`] keys, or two keys share a name.
    TooManyKeys,
    /// A key does not belong to this schema, or was used with a different value type.
    KeyMismatch,
    /// A handle (board, group, state, action) does not name a live object.
    InvalidHandle,
    /// A composite node was closed without children.
    EmptyComposite {
        /// The node, in build order.
        node: u32,
    },
    /// A decorator was left without its single child.
    MissingChild {
        /// The node, in build order.
        node: u32,
    },
    /// `end` was called with nothing open, a node was added after the root closed, or the
    /// build finished with nodes still open.
    Unbalanced,
    /// More nodes, states, options, actions or children than the structure can index.
    TooLarge,
    /// An abort mode that can never fire where it was placed: lower-priority aborts need a
    /// selector-like parent, self aborts need an observed condition.
    InvalidAbort {
        /// The node, in build order.
        node: u32,
    },
    /// A parameter is out of range (a zero interval, a policy above the child count,
    /// an inverted range).
    InvalidParameter,
    /// A curve's points are empty or not strictly increasing in x.
    InvalidCurve,
    /// A state machine's hierarchy is malformed: a composite without an initial child, or a
    /// transition between unknown states.
    InvalidMachine,
    /// A planning domain uses more facts than [`FactSet`] holds.
    TooManyFacts,
}

impl core::fmt::Display for AiError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            AiError::TooManyKeys => write!(f, "too many blackboard keys, or a repeated key name"),
            AiError::KeyMismatch => {
                write!(f, "key does not belong to this schema or has another type")
            }
            AiError::InvalidHandle => write!(f, "handle does not name a live object"),
            AiError::EmptyComposite { node } => write!(f, "composite node {node} has no children"),
            AiError::MissingChild { node } => write!(f, "decorator node {node} has no child"),
            AiError::Unbalanced => write!(f, "tree builder open and end calls do not balance"),
            AiError::TooLarge => write!(f, "structure exceeds its index range"),
            AiError::InvalidAbort { node } => {
                write!(
                    f,
                    "abort mode on node {node} can never fire where it is placed"
                )
            }
            AiError::InvalidParameter => write!(f, "parameter out of range"),
            AiError::InvalidCurve => write!(f, "curve points empty or not increasing in x"),
            AiError::InvalidMachine => {
                write!(f, "state machine hierarchy or transition is malformed")
            }
            AiError::TooManyFacts => {
                write!(f, "planning domain uses more facts than a fact set holds")
            }
        }
    }
}

impl std::error::Error for AiError {}

/// Clamp to `[0, 1]`.
pub(crate) fn unit(x: Fixed) -> Fixed {
    x.clamp(Fixed::ZERO, Fixed::ONE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use renew_rng::{Seed, StreamId};
    struct Game;
    impl Conditions for Game {
        fn condition(&mut self, condition: ConditionId, _: &mut Context<'_>) -> bool {
            condition == ConditionId(1)
        }
    }
    impl StateHooks for Game {}
    impl Tasks for Game {
        fn run(&mut self, _: TaskId, _: &mut TaskCall, _: &mut Context<'_>) -> Status {
            Status::Success
        }
    }
    #[test]
    fn default_hooks_do_not_change_board_or_task_memory() {
        let mut schema = BlackboardSchema::new();
        let a = schema
            .add_with_default("left", Scope::Agent, 1_i64)
            .unwrap();
        let b = schema
            .add_with_default("right", Scope::Agent, 2_i64)
            .unwrap();
        let mut boards = Blackboards::new(schema);
        let id = boards.add_agent();
        let mut rng = Rng::new(Seed::from_u64(7), StreamId::from_name("hooks"));
        let mut ctx = Context::new(&mut boards, id, &mut rng, 0);
        let before = ctx.boards.digest();
        let mut call = TaskCall::default();
        call.memory[0] = 4;
        Game.enter(StateId(1), &mut ctx);
        Game.service(ServiceId(0), &mut ctx);
        Game.transition(TaskId(1), &mut ctx);
        assert_eq!(Game.run(TaskId(1), &mut call, &mut ctx), Status::Success);
        Game.abort(TaskId(1), &mut call, &mut ctx);
        assert_eq!(call.memory[0], 4);
        assert_eq!(before, ctx.boards.digest());
        assert!(Condition::NotGame(ConditionId(0)).evaluate(&mut Game, &mut ctx));
        assert!(KeyCondition::equals(a, 1).evaluate(ctx.boards, id));
        let pair = Condition::KeyPair(KeyPairCondition::new(a, Compare::Less, b));
        let epoch = ctx.boards.epoch();
        assert!(pair.evaluate(&mut Game, &mut ctx));
        assert!(!pair.may_have_changed(&ctx, epoch));
        ctx.boards.set(id, b, 0);
        assert!(pair.may_have_changed(&ctx, epoch));
        assert!(!pair.evaluate(&mut Game, &mut ctx));
    }

    #[test]
    fn build_errors_name_the_affected_part() {
        use AiError::*;
        for (err, label) in [
            (TooManyKeys, "key"),
            (KeyMismatch, "schema"),
            (InvalidHandle, "handle"),
            (EmptyComposite { node: 3 }, "node 3"),
            (MissingChild { node: 7 }, "node 7"),
            (Unbalanced, "balance"),
            (TooLarge, "index"),
            (InvalidAbort { node: 2 }, "node 2"),
            (InvalidParameter, "parameter"),
            (InvalidCurve, "curve"),
            (InvalidMachine, "state"),
            (TooManyFacts, "fact"),
        ] {
            assert!(err.to_string().contains(label));
        }
    }
}
