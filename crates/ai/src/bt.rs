//! Behaviour trees: composites, decorators with observer aborts, services, and leaf tasks the
//! game supplies.
//!
//! A [`BehaviorTree`] is an immutable definition shared by every agent that runs it; each agent
//! owns a [`BtInstance`] with the running state of every node. A tick walks from the root down
//! the running path: composites resume the child that was running, guards on that path re-check
//! their conditions when what they observe has changed, selectors check the guards of the
//! higher-priority children they skipped, and services on the path run when they are due.

use core::num::{NonZeroU32, NonZeroU64};

use renew_fixed::{Digest, Fixed};

use crate::{
    AiError, Condition, Context, DebugKind, DebugSnapshot, ServiceId, Status, TASK_MEMORY,
    TaskCall, TaskId, Tasks, Value,
};

/// The deepest nesting a tree may have (ticks recurse once per level).
const MAX_DEPTH: u16 = 256;

/// What a guard or cooldown aborts when its condition changes while it is observing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AbortMode {
    /// Checked only when the branch is entered.
    #[default]
    None,
    /// While the guarded branch runs, the condition turning false fails the branch
    /// (the mode other engines call "self").
    SelfBranch,
    /// While a later sibling of the guarded branch runs under the same selector, the condition
    /// turning true aborts that sibling and the selector restarts from the guarded branch. The
    /// takeover happens only if the guarded branch can start (every guard and cooldown on its
    /// way to a first leaf lets it in); until then the running sibling is left alone and the
    /// takeover waits for as long as the condition keeps holding.
    LowerPriority,
    /// Both [`AbortMode::SelfBranch`] and [`AbortMode::LowerPriority`].
    Both,
}

impl AbortMode {
    const fn own(self) -> bool {
        matches!(self, AbortMode::SelfBranch | AbortMode::Both)
    }
    const fn lower(self) -> bool {
        matches!(self, AbortMode::LowerPriority | AbortMode::Both)
    }
}

/// When an observing guard reacts to a change of the key it watches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Notify {
    /// Only when the condition's result changes.
    #[default]
    ResultChange,
    /// Also whenever the watched key's value changes while the condition holds: a running
    /// guarded branch restarts, a lower-priority branch is aborted. Applies to blackboard
    /// conditions; a game condition behaves as [`Notify::ResultChange`].
    ValueChange,
}

/// How many children of a parallel node must succeed (or fail) for it to succeed (or fail).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ParallelPolicy {
    /// One child.
    One,
    /// Every child.
    All,
    /// At least this many children (1 up to the child count).
    AtLeast(u16),
}

impl ParallelPolicy {
    fn needed(self, children: u16) -> u16 {
        match self {
            ParallelPolicy::One => 1,
            ParallelPolicy::All => children,
            ParallelPolicy::AtLeast(n) => n.min(children),
        }
    }
}

/// A node of a behaviour tree: its index in preorder (the root is 0).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(pub u16);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Sequence,
    Selector,
    RandomSequence,
    RandomSelector,
    WeightedSelector {
        start: u32,
        len: u16,
    },
    Parallel {
        success: ParallelPolicy,
        failure: ParallelPolicy,
    },
    SimpleParallel {
        wait: bool,
    },
    Inverter,
    ForceSuccess,
    ForceFailure,
    Repeat {
        times: u32,
    },
    Retry {
        attempts: u32,
    },
    Cooldown {
        ticks: u32,
        abort: AbortMode,
    },
    Timeout {
        ticks: u32,
    },
    Guard {
        condition: Condition,
        abort: AbortMode,
        notify: Notify,
    },
    Task(TaskId),
    Wait {
        ticks: u32,
        deviation: u32,
    },
    SetKey {
        slot: u16,
        value: Value,
    },
    Succeed,
    Fail,
}

impl Kind {
    const fn is_composite(self) -> bool {
        matches!(
            self,
            Kind::Sequence
                | Kind::Selector
                | Kind::RandomSequence
                | Kind::RandomSelector
                | Kind::WeightedSelector { .. }
                | Kind::Parallel { .. }
                | Kind::SimpleParallel { .. }
        )
    }

    const fn is_decorator(self) -> bool {
        matches!(
            self,
            Kind::Inverter
                | Kind::ForceSuccess
                | Kind::ForceFailure
                | Kind::Repeat { .. }
                | Kind::Retry { .. }
                | Kind::Cooldown { .. }
                | Kind::Timeout { .. }
                | Kind::Guard { .. }
        )
    }

    const fn is_shuffled(self) -> bool {
        matches!(
            self,
            Kind::RandomSequence | Kind::RandomSelector | Kind::WeightedSelector { .. }
        )
    }

    const fn is_selector_like(self) -> bool {
        matches!(
            self,
            Kind::Selector | Kind::RandomSelector | Kind::WeightedSelector { .. }
        )
    }

    const fn label(self) -> &'static str {
        match self {
            Kind::Sequence => "sequence",
            Kind::Selector => "selector",
            Kind::RandomSequence => "random sequence",
            Kind::RandomSelector => "random selector",
            Kind::WeightedSelector { .. } => "weighted selector",
            Kind::Parallel { .. } => "parallel",
            Kind::SimpleParallel { .. } => "simple parallel",
            Kind::Inverter => "inverter",
            Kind::ForceSuccess => "force success",
            Kind::ForceFailure => "force failure",
            Kind::Repeat { .. } => "repeat",
            Kind::Retry { .. } => "retry",
            Kind::Cooldown { .. } => "cooldown",
            Kind::Timeout { .. } => "timeout",
            Kind::Guard { .. } => "guard",
            Kind::Task(_) => "task",
            Kind::Wait { .. } => "wait",
            Kind::SetKey { .. } => "set key",
            Kind::Succeed => "succeed",
            Kind::Fail => "fail",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ServiceDef {
    id: ServiceId,
    interval: u32,
    deviation: u32,
    on_start: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Node {
    kind: Kind,
    parent: u16,
    depth: u16,
    first_child: u32,
    child_count: u16,
    order_start: u32,
    service_start: u32,
    service_count: u16,
    name_start: u32,
    name_len: u32,
}

/// No parent (the root).
const NO_PARENT: u16 = u16::MAX;

/// An immutable behaviour tree definition, built with [`TreeBuilder`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BehaviorTree {
    nodes: Vec<Node>,
    children: Vec<u16>,
    weights: Vec<Fixed>,
    services: Vec<ServiceDef>,
    names: String,
    order_len: usize,
}

const RESULT_NONE: u8 = 0;
const GUARD_UNKNOWN: u8 = 0;
const GUARD_FALSE: u8 = 1;
const GUARD_TRUE: u8 = 2;
/// Holds, and asked a selector to take over from a lower-priority branch, but the guarded
/// branch could not start: asks again at every check until it can, or until it stops holding.
const GUARD_PENDING: u8 = 3;

const fn result_code(s: Status) -> u8 {
    s.code() + 1
}

const fn result_of(code: u8) -> Option<Status> {
    match code {
        1 => Some(Status::Success),
        2 => Some(Status::Failure),
        3 => Some(Status::Running),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct NodeState {
    running: bool,
    /// Last result (`RESULT_NONE` while running or never run).
    result: u8,
    /// A guard's or cooldown's last observed answer.
    guard: u8,
    /// Composite: position in the (possibly shuffled) child order. Simple parallel: the main
    /// child's result.
    cursor: u16,
    /// Repeat and retry iterations; parallel successes.
    count: u32,
    /// Parallel failures.
    failures: u32,
    /// Wait end, timeout deadline, cooldown ready tick.
    until: u64,
    /// The blackboard epoch at which a guard last evaluated its condition.
    seen: u64,
}

/// One agent's running state for one [`BehaviorTree`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BtInstance {
    nodes: Vec<NodeState>,
    memory: Vec<[i64; TASK_MEMORY]>,
    order: Vec<u16>,
    service_due: Vec<u64>,
    /// The last tick each service's composite was on the running path (`NEVER` before).
    service_seen: Vec<u64>,
    /// The tick of the tree tick before the current one, and of the current one (`NEVER`
    /// before): a composite seen at the previous tree tick is continuing, however many
    /// simulation ticks apart the tree is ticked.
    previous_tick: u64,
    current_tick: u64,
    status: Option<Status>,
}

/// No tick yet.
const NEVER: u64 = u64::MAX;

impl BtInstance {
    /// The root's result at the last tick (`None` before the first).
    #[must_use]
    pub fn status(&self) -> Option<Status> {
        self.status
    }

    /// True when `node` is on the running path.
    #[must_use]
    pub fn is_running(&self, node: NodeId) -> bool {
        self.nodes
            .get(usize::from(node.0))
            .is_some_and(|s| s.running)
    }

    /// How `node` last finished (`None` while it runs or if it never ran). A node interrupted
    /// by an abort reads as failed.
    #[must_use]
    pub fn last_result(&self, node: NodeId) -> Option<Status> {
        self.nodes
            .get(usize::from(node.0))
            .and_then(|s| result_of(s.result))
    }

    /// FNV-1a over every node's state, task memory, shuffled orders and service schedules.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut d = Digest::new();
        d.write_u8(self.status.map_or(0xFF, Status::code));
        d.write_u64(self.previous_tick);
        d.write_u64(self.current_tick);
        d.write_len(self.nodes.len());
        for s in &self.nodes {
            d.write_bool(s.running);
            d.write_u8(s.result);
            d.write_u8(s.guard);
            d.write_u16(s.cursor);
            d.write_u32(s.count);
            d.write_u32(s.failures);
            d.write_u64(s.until);
            d.write_u64(s.seen);
        }
        for m in &self.memory {
            for &w in m {
                d.write_i64(w);
            }
        }
        d.write_len(self.order.len());
        for &o in &self.order {
            d.write_u16(o);
        }
        d.write_len(self.service_due.len());
        for (&due, &seen) in self.service_due.iter().zip(&self.service_seen) {
            d.write_u64(due);
            d.write_u64(seen);
        }
        d.finish()
    }
}

impl BehaviorTree {
    /// A fresh instance for one agent: nothing running.
    #[must_use]
    pub fn instance(&self) -> BtInstance {
        let mut order = vec![0u16; self.order_len];
        for n in &self.nodes {
            if n.kind.is_shuffled() {
                for i in 0..n.child_count {
                    order[n.order_start as usize + usize::from(i)] = i;
                }
            }
        }
        BtInstance {
            nodes: vec![NodeState::default(); self.nodes.len()],
            memory: vec![[0; TASK_MEMORY]; self.nodes.len()],
            order,
            service_due: vec![0; self.services.len()],
            service_seen: vec![NEVER; self.services.len()],
            previous_tick: NEVER,
            current_tick: NEVER,
            status: None,
        }
    }

    /// The number of nodes.
    #[must_use]
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// A node's name: the one given with [`TreeBuilder::name`], or its kind.
    #[must_use]
    pub fn name(&self, node: NodeId) -> &str {
        let Some(n) = self.nodes.get(usize::from(node.0)) else {
            return "";
        };
        if n.name_len == 0 {
            return n.kind.label();
        }
        let start = n.name_start as usize;
        self.names
            .get(start..start + n.name_len as usize)
            .unwrap_or("")
    }

    /// A node's parent (`None` for the root or an unknown node).
    #[must_use]
    pub fn parent(&self, node: NodeId) -> Option<NodeId> {
        let n = self.nodes.get(usize::from(node.0))?;
        (n.parent != NO_PARENT).then_some(NodeId(n.parent))
    }

    /// A node's children, in authored order.
    #[must_use]
    pub fn children(&self, node: NodeId) -> &[u16] {
        self.nodes.get(usize::from(node.0)).map_or(&[], |n| {
            let s = n.first_child as usize;
            &self.children[s..s + usize::from(n.child_count)]
        })
    }

    fn fits(&self, inst: &BtInstance) -> bool {
        inst.nodes.len() == self.nodes.len()
            && inst.order.len() == self.order_len
            && inst.service_due.len() == self.services.len()
            && inst.service_seen.len() == self.services.len()
    }

    /// Run one tick from the root and return the root's status. A finished tree starts again
    /// at the next tick. An instance made for another tree is reset to fit this one first.
    pub fn tick<T: Tasks + ?Sized>(
        &self,
        inst: &mut BtInstance,
        game: &mut T,
        ctx: &mut Context<'_>,
    ) -> Status {
        if !self.fits(inst) {
            *inst = self.instance();
        }
        if inst.current_tick != ctx.tick {
            inst.previous_tick = inst.current_tick;
            inst.current_tick = ctx.tick;
        }
        let s = self.exec(0, inst, game, ctx);
        inst.status = Some(s);
        s
    }

    /// Interrupt everything running (each running task gets [`Tasks::abort`]); the next tick
    /// starts from the root.
    pub fn abort<T: Tasks + ?Sized>(
        &self,
        inst: &mut BtInstance,
        game: &mut T,
        ctx: &mut Context<'_>,
    ) {
        if !self.fits(inst) {
            *inst = self.instance();
            return;
        }
        self.abort_node(0, inst, game, ctx);
    }

    /// One line per node in preorder: depth, name, running flag and last result. The value is
    /// the ticks left at `tick` for waits, timeouts and cooldowns, a weighted child's weight,
    /// and zero otherwise.
    pub fn inspect(&self, inst: &BtInstance, tick: u64, out: &mut DebugSnapshot) {
        for (i, n) in self.nodes.iter().enumerate() {
            let st = inst.nodes.get(i).copied().unwrap_or_default();
            let value = match n.kind {
                Kind::Wait { .. } | Kind::Timeout { .. } | Kind::Cooldown { .. } => {
                    let left = st.until.saturating_sub(tick);
                    Fixed::from_int(i32::try_from(left).unwrap_or(i32::MAX))
                }
                _ => self.weight_of(i).unwrap_or(Fixed::ZERO),
            };
            let status = if st.running {
                Some(Status::Running)
            } else {
                result_of(st.result)
            };
            out.push(
                n.depth,
                DebugKind::Node,
                i as u64,
                st.running,
                status,
                value,
                self.name(NodeId(i as u16)),
            );
        }
    }

    fn weight_of(&self, node: usize) -> Option<Fixed> {
        let parent = self.nodes[node].parent;
        if parent == NO_PARENT {
            return None;
        }
        let p = &self.nodes[usize::from(parent)];
        let Kind::WeightedSelector { start, .. } = p.kind else {
            return None;
        };
        let pos = self
            .children(NodeId(parent))
            .iter()
            .position(|&c| usize::from(c) == node)?;
        self.weights.get(start as usize + pos).copied()
    }

    fn child(&self, node: usize, position: u16) -> usize {
        let n = &self.nodes[node];
        usize::from(self.children[n.first_child as usize + usize::from(position)])
    }

    fn ordered_child(&self, inst: &BtInstance, node: usize, position: u16) -> usize {
        let n = &self.nodes[node];
        let p = if n.kind.is_shuffled() {
            inst.order[n.order_start as usize + usize::from(position)]
        } else {
            position
        };
        self.child(node, p)
    }

    // One arm per node kind: splitting the dispatch would scatter the semantics, not simplify them.
    #[allow(clippy::too_many_lines)]
    fn exec<T: Tasks + ?Sized>(
        &self,
        id: usize,
        inst: &mut BtInstance,
        game: &mut T,
        ctx: &mut Context<'_>,
    ) -> Status {
        let node = self.nodes[id];
        let entering = !inst.nodes[id].running;
        if entering {
            let st = &mut inst.nodes[id];
            st.running = true;
            st.result = RESULT_NONE;
            st.cursor = 0;
            st.count = 0;
            st.failures = 0;
        }
        self.run_services(&node, entering, inst, game, ctx);
        let status = match node.kind {
            Kind::Sequence | Kind::RandomSequence => self.sequence(id, entering, inst, game, ctx),
            Kind::Selector | Kind::RandomSelector | Kind::WeightedSelector { .. } => {
                self.selector(id, entering, inst, game, ctx)
            }
            Kind::Parallel { success, failure } => {
                self.parallel(id, entering, success, failure, inst, game, ctx)
            }
            Kind::SimpleParallel { wait } => self.simple_parallel(id, wait, inst, game, ctx),
            Kind::Inverter => match self.exec(self.child(id, 0), inst, game, ctx) {
                Status::Success => Status::Failure,
                Status::Failure => Status::Success,
                Status::Running => Status::Running,
            },
            Kind::ForceSuccess => match self.exec(self.child(id, 0), inst, game, ctx) {
                Status::Running => Status::Running,
                _ => Status::Success,
            },
            Kind::ForceFailure => match self.exec(self.child(id, 0), inst, game, ctx) {
                Status::Running => Status::Running,
                _ => Status::Failure,
            },
            Kind::Repeat { times } => match self.exec(self.child(id, 0), inst, game, ctx) {
                Status::Success => {
                    let st = &mut inst.nodes[id];
                    st.count = st.count.saturating_add(1);
                    if times > 0 && st.count >= times {
                        Status::Success
                    } else {
                        Status::Running
                    }
                }
                other => other,
            },
            Kind::Retry { attempts } => match self.exec(self.child(id, 0), inst, game, ctx) {
                Status::Failure => {
                    let st = &mut inst.nodes[id];
                    st.count = st.count.saturating_add(1);
                    if attempts > 0 && st.count >= attempts {
                        Status::Failure
                    } else {
                        Status::Running
                    }
                }
                other => other,
            },
            Kind::Cooldown { ticks, .. } => {
                if entering && ctx.tick < inst.nodes[id].until {
                    inst.nodes[id].guard = GUARD_FALSE;
                    Status::Failure
                } else {
                    inst.nodes[id].guard = GUARD_TRUE;
                    let s = self.exec(self.child(id, 0), inst, game, ctx);
                    if s != Status::Running {
                        inst.nodes[id].until = ctx.tick.saturating_add(u64::from(ticks));
                    }
                    s
                }
            }
            Kind::Timeout { ticks } => {
                if entering {
                    inst.nodes[id].until = ctx.tick.saturating_add(u64::from(ticks));
                    self.exec(self.child(id, 0), inst, game, ctx)
                } else if ctx.tick >= inst.nodes[id].until {
                    self.abort_node(self.child(id, 0), inst, game, ctx);
                    Status::Failure
                } else {
                    self.exec(self.child(id, 0), inst, game, ctx)
                }
            }
            Kind::Guard {
                condition,
                abort,
                notify,
            } => self.guard(id, entering, condition, abort, notify, inst, game, ctx),
            Kind::Task(task) => {
                let mut call = TaskCall {
                    first: entering,
                    memory: if entering {
                        [0; TASK_MEMORY]
                    } else {
                        inst.memory[id]
                    },
                    source: id as u32,
                };
                let s = game.run(task, &mut call, ctx);
                inst.memory[id] = call.memory;
                s
            }
            Kind::Wait { ticks, deviation } => {
                if entering {
                    let len = jitter(ticks, deviation, ctx);
                    inst.nodes[id].until = ctx.tick.saturating_add(u64::from(len));
                }
                if ctx.tick >= inst.nodes[id].until {
                    Status::Success
                } else {
                    Status::Running
                }
            }
            Kind::SetKey { slot, value } => {
                let fits = ctx
                    .boards
                    .schema()
                    .info(slot)
                    .is_some_and(|k| value.kind().is_none_or(|v| v == k.kind));
                if fits && ctx.boards.contains(ctx.agent) {
                    ctx.boards.set_value(ctx.agent, slot, value);
                    Status::Success
                } else {
                    Status::Failure
                }
            }
            Kind::Succeed => Status::Success,
            Kind::Fail => Status::Failure,
        };
        if status != Status::Running {
            let st = &mut inst.nodes[id];
            st.running = false;
            st.result = result_code(status);
        }
        status
    }

    fn run_services<T: Tasks + ?Sized>(
        &self,
        node: &Node,
        entering: bool,
        inst: &mut BtInstance,
        game: &mut T,
        ctx: &mut Context<'_>,
    ) {
        for i in 0..usize::from(node.service_count) {
            let at = node.service_start as usize + i;
            let s = self.services[at];
            // A composite re-entered at the tree tick after the one it last ran in (a branch
            // that finishes and starts again every time the tree is ticked, however far apart
            // those ticks are) continues its schedule; only a branch that was away from the
            // running path for a tree tick or more starts a fresh one.
            let seen = inst.service_seen[at];
            let continuing =
                !entering || (seen != NEVER && (seen == inst.previous_tick || seen == ctx.tick));
            inst.service_seen[at] = ctx.tick;
            let due = if continuing {
                if ctx.tick >= inst.service_due[at] {
                    game.service(s.id, ctx);
                    true
                } else {
                    false
                }
            } else if s.on_start {
                game.service(s.id, ctx);
                true
            } else {
                // First run one interval after the branch starts.
                inst.service_due[at] = ctx
                    .tick
                    .saturating_add(u64::from(jitter(s.interval, s.deviation, ctx).max(1)));
                false
            };
            if due {
                inst.service_due[at] = ctx
                    .tick
                    .saturating_add(u64::from(jitter(s.interval, s.deviation, ctx).max(1)));
            }
        }
    }

    fn shuffle(&self, id: usize, inst: &mut BtInstance, ctx: &mut Context<'_>) {
        let n = self.nodes[id];
        let start = n.order_start as usize;
        let count = usize::from(n.child_count);
        let order = &mut inst.order[start..start + count];
        for (i, o) in order.iter_mut().enumerate() {
            *o = i as u16;
        }
        // Both callers check is_shuffled. Only weighted selectors have a
        // weight table, random selectors and sequences use Fisher-Yates.
        if let Kind::WeightedSelector { start: w, .. } = n.kind {
            let weights = &self.weights[w as usize..w as usize + count];
            // Sampling without replacement: each draw picks among the children not yet
            // placed in proportion to weight. Zero-weight children go last, in order.
            for placed in 0..count {
                let total: i64 = order[placed..]
                    .iter()
                    .map(|&c| weights[usize::from(c)].to_bits())
                    .sum();
                let Some(total) = NonZeroU64::new(total.max(0) as u64) else {
                    break;
                };
                let mut r = i64::try_from(ctx.rng.below_u64(total)).unwrap_or(0);
                let mut pick = placed;
                for (k, &c) in order.iter().enumerate().skip(placed) {
                    let w = weights[usize::from(c)].to_bits();
                    if r < w {
                        pick = k;
                        break;
                    }
                    r -= w;
                }
                // Keep the rest in authored order: rotate the pick to the front.
                order[placed..=pick].rotate_right(1);
            }
        } else {
            for i in (1..count).rev() {
                let j = NonZeroU32::new(i as u32 + 1).map_or(0, |b| ctx.rng.below_u32(b));
                order.swap(i, j as usize);
            }
        }
    }

    fn sequence<T: Tasks + ?Sized>(
        &self,
        id: usize,
        entering: bool,
        inst: &mut BtInstance,
        game: &mut T,
        ctx: &mut Context<'_>,
    ) -> Status {
        if entering && self.nodes[id].kind.is_shuffled() {
            self.shuffle(id, inst, ctx);
        }
        loop {
            let cursor = inst.nodes[id].cursor;
            if cursor >= self.nodes[id].child_count {
                return Status::Success;
            }
            let child = self.ordered_child(inst, id, cursor);
            match self.exec(child, inst, game, ctx) {
                Status::Success => inst.nodes[id].cursor += 1,
                other => return other,
            }
        }
    }

    fn selector<T: Tasks + ?Sized>(
        &self,
        id: usize,
        entering: bool,
        inst: &mut BtInstance,
        game: &mut T,
        ctx: &mut Context<'_>,
    ) -> Status {
        if entering {
            if self.nodes[id].kind.is_shuffled() {
                self.shuffle(id, inst, ctx);
            }
        } else {
            let running = inst.nodes[id].cursor;
            for position in 0..running {
                let top = self.ordered_child(inst, id, position);
                if self.lower_priority_fires(top, inst, game, ctx) {
                    let current = self.ordered_child(inst, id, running);
                    self.abort_node(current, inst, game, ctx);
                    inst.nodes[id].cursor = position;
                    break;
                }
            }
        }
        loop {
            let cursor = inst.nodes[id].cursor;
            if cursor >= self.nodes[id].child_count {
                return Status::Failure;
            }
            let child = self.ordered_child(inst, id, cursor);
            match self.exec(child, inst, game, ctx) {
                Status::Failure => inst.nodes[id].cursor += 1,
                other => return other,
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn parallel<T: Tasks + ?Sized>(
        &self,
        id: usize,
        entering: bool,
        success: ParallelPolicy,
        failure: ParallelPolicy,
        inst: &mut BtInstance,
        game: &mut T,
        ctx: &mut Context<'_>,
    ) -> Status {
        let count = self.nodes[id].child_count;
        if entering {
            for position in 0..count {
                let c = self.child(id, position);
                inst.nodes[c].result = RESULT_NONE;
            }
        }
        let need_success = u32::from(success.needed(count));
        let need_failure = u32::from(failure.needed(count));
        for position in 0..count {
            let c = self.child(id, position);
            if !inst.nodes[c].running && inst.nodes[c].result != RESULT_NONE {
                continue;
            }
            match self.exec(c, inst, game, ctx) {
                Status::Running => continue,
                Status::Success => inst.nodes[id].count += 1,
                Status::Failure => inst.nodes[id].failures += 1,
            }
            let st = inst.nodes[id];
            let verdict = if st.failures >= need_failure {
                Some(Status::Failure)
            } else if st.count >= need_success {
                Some(Status::Success)
            } else {
                None
            };
            if let Some(v) = verdict {
                for p in 0..count {
                    self.abort_node(self.child(id, p), inst, game, ctx);
                }
                return v;
            }
        }
        let st = inst.nodes[id];
        if st.count + st.failures >= u32::from(count) {
            // Every child finished and neither policy was met.
            Status::Failure
        } else {
            Status::Running
        }
    }

    fn simple_parallel<T: Tasks + ?Sized>(
        &self,
        id: usize,
        wait: bool,
        inst: &mut BtInstance,
        game: &mut T,
        ctx: &mut Context<'_>,
    ) -> Status {
        let main = self.child(id, 0);
        let background = self.child(id, 1);
        if inst.nodes[id].cursor == 0 {
            let s = self.exec(main, inst, game, ctx);
            if s != Status::Running {
                inst.nodes[id].cursor = u16::from(result_code(s));
            }
        }
        let Some(main_result) = result_of(inst.nodes[id].cursor as u8) else {
            // The main task still runs: keep the background branch going, restarting it
            // (at most once per tick) whenever it finishes.
            self.exec(background, inst, game, ctx);
            return Status::Running;
        };
        if !wait {
            self.abort_node(background, inst, game, ctx);
            return main_result;
        }
        if inst.nodes[background].running
            && self.exec(background, inst, game, ctx) == Status::Running
        {
            return Status::Running;
        }
        main_result
    }

    /// Evaluate a guard's condition, reusing the last answer when nothing it observes changed.
    /// Returns (holds, the watched key changed since the guard last looked).
    fn guard_value<T: Tasks + ?Sized>(
        id: usize,
        condition: &Condition,
        inst: &mut BtInstance,
        game: &mut T,
        ctx: &mut Context<'_>,
    ) -> (bool, bool) {
        let st = inst.nodes[id];
        let looked = st.guard != GUARD_UNKNOWN;
        if looked && !condition.may_have_changed(ctx, st.seen) {
            return (st.guard >= GUARD_TRUE, false);
        }
        let holds = condition.evaluate(game, ctx);
        let st = &mut inst.nodes[id];
        st.guard = if holds { GUARD_TRUE } else { GUARD_FALSE };
        st.seen = ctx.boards.epoch();
        (holds, looked && condition.is_key_based())
    }

    #[allow(clippy::too_many_arguments)]
    fn guard<T: Tasks + ?Sized>(
        &self,
        id: usize,
        entering: bool,
        condition: Condition,
        abort: AbortMode,
        notify: Notify,
        inst: &mut BtInstance,
        game: &mut T,
        ctx: &mut Context<'_>,
    ) -> Status {
        let child = self.child(id, 0);
        if entering {
            if !Self::guard_value(id, &condition, inst, game, ctx).0 {
                return Status::Failure;
            }
            // Any takeover this guard was waiting for has now happened.
            inst.nodes[id].guard = GUARD_TRUE;
        } else if abort.own() {
            let (holds, key_changed) = Self::guard_value(id, &condition, inst, game, ctx);
            if !holds {
                self.abort_node(child, inst, game, ctx);
                return Status::Failure;
            }
            if notify == Notify::ValueChange && key_changed {
                // Restart the branch against the new value.
                self.abort_node(child, inst, game, ctx);
            }
        }
        self.exec(child, inst, game, ctx)
    }

    /// Whether the decorators heading the skipped child `top` ask to take over from a running
    /// lower-priority sibling: one observing decorator must fire, and every guard and cooldown
    /// in the chain must let the branch in.
    fn lower_priority_fires<T: Tasks + ?Sized>(
        &self,
        top: usize,
        inst: &mut BtInstance,
        game: &mut T,
        ctx: &mut Context<'_>,
    ) -> bool {
        let mut fired = false;
        let mut node = top;
        loop {
            match self.nodes[node].kind {
                Kind::Guard {
                    condition,
                    abort,
                    notify,
                } if abort.lower() => {
                    let before = inst.nodes[node].guard;
                    let (holds, key_changed) = Self::guard_value(node, &condition, inst, game, ctx);
                    // From false, unknown, or still waiting to take over.
                    let turned_true = holds && before != GUARD_TRUE;
                    fired |= match notify {
                        Notify::ResultChange => turned_true,
                        Notify::ValueChange => turned_true || (holds && key_changed),
                    };
                }
                Kind::Cooldown { abort, .. } if abort.lower() => {
                    let ready = ctx.tick >= inst.nodes[node].until;
                    let before = inst.nodes[node].guard;
                    inst.nodes[node].guard = if ready { GUARD_TRUE } else { GUARD_FALSE };
                    fired |= ready && before != GUARD_TRUE;
                }
                _ => {}
            }
            if !self.nodes[node].kind.is_decorator() {
                break;
            }
            node = self.child(node, 0);
        }
        if !fired {
            return false;
        }
        if self.can_start(top, inst, game, ctx) {
            return true;
        }
        // Blocked further down: leave the running branch alone, and keep asking.
        let mut node = top;
        loop {
            match self.nodes[node].kind {
                Kind::Guard { abort, .. } | Kind::Cooldown { abort, .. }
                    if abort.lower() && inst.nodes[node].guard >= GUARD_TRUE =>
                {
                    inst.nodes[node].guard = GUARD_PENDING;
                }
                _ => {}
            }
            if !self.nodes[node].kind.is_decorator() {
                return false;
            }
            node = self.child(node, 0);
        }
    }

    /// Whether a search entering `node` now would get past every guard and cooldown on its way
    /// to a first leaf: decorators must let it in, a sequence's first child must be able to
    /// start, a selector needs one child that can. Nodes whose outcome cannot be told without
    /// running them (tasks, parallels, random sequences, inverters and the like) count as able.
    fn can_start<T: Tasks + ?Sized>(
        &self,
        node: usize,
        inst: &mut BtInstance,
        game: &mut T,
        ctx: &mut Context<'_>,
    ) -> bool {
        match self.nodes[node].kind {
            Kind::Guard { condition, .. } => {
                Self::guard_value(node, &condition, inst, game, ctx).0
                    && self.can_start(self.child(node, 0), inst, game, ctx)
            }
            Kind::Cooldown { .. } => {
                ctx.tick >= inst.nodes[node].until
                    && self.can_start(self.child(node, 0), inst, game, ctx)
            }
            Kind::Timeout { .. } | Kind::Repeat { .. } | Kind::Sequence => {
                self.can_start(self.child(node, 0), inst, game, ctx)
            }
            Kind::Selector | Kind::RandomSelector | Kind::WeightedSelector { .. } => {
                (0..self.nodes[node].child_count)
                    .any(|p| self.can_start(self.child(node, p), inst, game, ctx))
            }
            Kind::Fail => false,
            _ => true,
        }
    }

    fn abort_node<T: Tasks + ?Sized>(
        &self,
        id: usize,
        inst: &mut BtInstance,
        game: &mut T,
        ctx: &mut Context<'_>,
    ) {
        if !inst.nodes[id].running {
            return;
        }
        let node = self.nodes[id];
        match node.kind {
            Kind::Task(task) => {
                let mut call = TaskCall {
                    first: false,
                    memory: inst.memory[id],
                    source: id as u32,
                };
                game.abort(task, &mut call, ctx);
                inst.memory[id] = call.memory;
            }
            Kind::Cooldown { ticks, .. } => {
                self.abort_node(self.child(id, 0), inst, game, ctx);
                inst.nodes[id].until = ctx.tick.saturating_add(u64::from(ticks));
            }
            _ => {
                for p in 0..node.child_count {
                    self.abort_node(self.child(id, p), inst, game, ctx);
                }
            }
        }
        let st = &mut inst.nodes[id];
        st.running = false;
        st.result = result_code(Status::Failure);
    }
}

/// `base` plus a uniform offset in `[-deviation, deviation]`, never below zero.
fn jitter(base: u32, deviation: u32, ctx: &mut Context<'_>) -> u32 {
    if deviation == 0 {
        return base;
    }
    let span = u64::from(deviation) * 2 + 1;
    let draw = NonZeroU64::new(span).map_or(0, |s| ctx.rng.below_u64(s));
    let offset = i64::try_from(draw).unwrap_or(0) - i64::from(deviation);
    (i64::from(base) + offset).clamp(0, i64::from(u32::MAX)) as u32
}

#[derive(Clone, Copy, Debug)]
struct BuildNode {
    kind: Kind,
    parent: u16,
    children: u16,
    name_start: u32,
    name_len: u32,
}

/// Builds a [`BehaviorTree`] in preorder.
///
/// Composites (`sequence`, `selector`, ...) stay open until [`TreeBuilder::end`]; decorators
/// (`inverter`, `guard`, ...) wrap the single node that follows them and close by themselves;
/// leaves (`task`, `wait`, ...) close at once. The first error is kept and returned by
/// [`TreeBuilder::build`], so calls chain without checks in between.
///
/// ```
/// use renew_ai::{AbortMode, Condition, ConditionId, Notify, TaskId, TreeBuilder};
///
/// let tree = TreeBuilder::new()
///     .selector()
///         .guard(Condition::Game(ConditionId(0)), AbortMode::LowerPriority, Notify::ResultChange)
///             .task(TaskId(1))
///         .sequence()
///             .task(TaskId(2))
///             .wait(10, 2)
///         .end()
///     .end()
///     .build()
///     .unwrap();
/// assert_eq!(tree.node_count(), 6);
/// ```
#[derive(Clone, Debug, Default)]
pub struct TreeBuilder {
    nodes: Vec<BuildNode>,
    open: Vec<u16>,
    weights: Vec<Fixed>,
    services: Vec<(u16, ServiceDef)>,
    names: String,
    error: Option<AiError>,
}

impl TreeBuilder {
    /// An empty builder.
    #[must_use]
    pub fn new() -> Self {
        TreeBuilder::default()
    }

    fn fail(&mut self, e: AiError) -> &mut Self {
        if self.error.is_none() {
            self.error = Some(e);
        }
        self
    }

    fn add(&mut self, kind: Kind) -> &mut Self {
        if self.error.is_some() {
            return self;
        }
        if !self.nodes.is_empty() && self.open.is_empty() {
            return self.fail(AiError::Unbalanced);
        }
        if self.nodes.len() >= usize::from(u16::MAX - 1) {
            return self.fail(AiError::TooLarge);
        }
        let id = self.nodes.len() as u16;
        let parent = self.open.last().copied().unwrap_or(NO_PARENT);
        if parent != NO_PARENT {
            let p = &mut self.nodes[usize::from(parent)];
            // The total node limit above also bounds every child count.
            p.children += 1;
        }
        self.nodes.push(BuildNode {
            kind,
            parent,
            children: 0,
            name_start: 0,
            name_len: 0,
        });
        if kind.is_composite() || kind.is_decorator() {
            self.open.push(id);
        } else {
            self.close_decorators();
        }
        self
    }

    /// Pop every decorator on top of the open stack that already has its child.
    fn close_decorators(&mut self) {
        while let Some(&top) = self.open.last() {
            let n = self.nodes[usize::from(top)];
            if n.kind.is_decorator() && n.children > 0 {
                self.open.pop();
            } else {
                break;
            }
        }
    }

    /// Open a sequence: runs children in order until one fails.
    pub fn sequence(&mut self) -> &mut Self {
        self.add(Kind::Sequence)
    }

    /// Open a selector: runs children in order until one succeeds.
    pub fn selector(&mut self) -> &mut Self {
        self.add(Kind::Selector)
    }

    /// Open a sequence whose children run in a fresh random order each time it starts.
    pub fn random_sequence(&mut self) -> &mut Self {
        self.add(Kind::RandomSequence)
    }

    /// Open a selector whose children are tried in a fresh random order each time it starts.
    pub fn random_selector(&mut self) -> &mut Self {
        self.add(Kind::RandomSelector)
    }

    /// Open a selector that orders its children by weighted random sampling without
    /// replacement each time it starts: a child with twice the weight is twice as likely to
    /// be tried first. Zero-weight children are tried last, in authored order. `weights` has
    /// one entry per child (checked at build); they must be non-negative and their sum must
    /// fit a [`Fixed`] (otherwise [`AiError::InvalidParameter`]).
    pub fn weighted_selector(&mut self, weights: &[Fixed]) -> &mut Self {
        // Non-negative, and summing without overflow (the sampler adds them up).
        let fits = weights.iter().try_fold(0i64, |sum, w| {
            (w.to_bits() >= 0)
                .then(|| sum.checked_add(w.to_bits()))
                .flatten()
        });
        if fits.is_none() {
            return self.fail(AiError::InvalidParameter);
        }
        let Ok(len) = u16::try_from(weights.len()) else {
            return self.fail(AiError::TooLarge);
        };
        let start = self.weights.len() as u32;
        self.weights.extend_from_slice(weights);
        self.add(Kind::WeightedSelector { start, len })
    }

    /// Open a parallel node: every child runs each tick. It fails as soon as `failure` children
    /// have failed, otherwise succeeds as soon as `success` children have succeeded (failure is
    /// checked first), and fails when every child finished without either; finishing aborts the
    /// children still running.
    pub fn parallel(&mut self, success: ParallelPolicy, failure: ParallelPolicy) -> &mut Self {
        self.add(Kind::Parallel { success, failure })
    }

    /// Open a main-and-background parallel with exactly two children: the first is the main
    /// task, the second a background branch restarted whenever it finishes while the main task
    /// runs. The node finishes with the main task's result; with `wait_for_background` it first
    /// lets a running background branch finish, otherwise it aborts it.
    pub fn simple_parallel(&mut self, wait_for_background: bool) -> &mut Self {
        self.add(Kind::SimpleParallel {
            wait: wait_for_background,
        })
    }

    /// Close the innermost open composite.
    pub fn end(&mut self) -> &mut Self {
        if self.error.is_some() {
            return self;
        }
        match self.open.last().copied() {
            Some(top) if self.nodes[usize::from(top)].kind.is_composite() => {
                if self.nodes[usize::from(top)].children == 0 {
                    return self.fail(AiError::EmptyComposite {
                        node: u32::from(top),
                    });
                }
                self.open.pop();
                self.close_decorators();
                self
            }
            Some(top) => self.fail(AiError::MissingChild {
                node: u32::from(top),
            }),
            None => self.fail(AiError::Unbalanced),
        }
    }

    /// Wrap the next node: success becomes failure and failure success.
    pub fn inverter(&mut self) -> &mut Self {
        self.add(Kind::Inverter)
    }

    /// Wrap the next node: any finish becomes success.
    pub fn force_success(&mut self) -> &mut Self {
        self.add(Kind::ForceSuccess)
    }

    /// Wrap the next node: any finish becomes failure.
    pub fn force_failure(&mut self) -> &mut Self {
        self.add(Kind::ForceFailure)
    }

    /// Wrap the next node: run it `times` times while it succeeds (0 = forever), at most one
    /// iteration starting per tick. A failure fails the repeat.
    pub fn repeat(&mut self, times: u32) -> &mut Self {
        self.add(Kind::Repeat { times })
    }

    /// Wrap the next node: run it again after a failure, up to `attempts` runs in all
    /// (0 = until it succeeds), at most one attempt starting per tick.
    pub fn retry(&mut self, attempts: u32) -> &mut Self {
        self.add(Kind::Retry { attempts })
    }

    /// Wrap the next node: after it finishes or is aborted, it cannot start again for `ticks`
    /// ticks (the cooldown fails instead). With [`AbortMode::LowerPriority`] the cooldown ending
    /// aborts a running lower-priority sibling.
    pub fn cooldown(&mut self, ticks: u32, abort: AbortMode) -> &mut Self {
        if abort.own() {
            // A cooldown never closes on a running branch.
            let node = self.nodes.len() as u32;
            return self.fail(AiError::InvalidAbort { node });
        }
        self.add(Kind::Cooldown { ticks, abort })
    }

    /// Wrap the next node: if it is still running `ticks` ticks after it started, abort it and
    /// fail.
    pub fn timeout(&mut self, ticks: u32) -> &mut Self {
        if ticks == 0 {
            return self.fail(AiError::InvalidParameter);
        }
        self.add(Kind::Timeout { ticks })
    }

    /// Wrap the next node in a condition checked on entry and, depending on `abort`, observed
    /// afterwards (see [`AbortMode`] and [`Notify`]).
    pub fn guard(&mut self, condition: Condition, abort: AbortMode, notify: Notify) -> &mut Self {
        self.add(Kind::Guard {
            condition,
            abort,
            notify,
        })
    }

    /// A leaf that runs a game task through [`Tasks::run`].
    pub fn task(&mut self, task: TaskId) -> &mut Self {
        self.add(Kind::Task(task))
    }

    /// A leaf that succeeds after `ticks` ticks, plus or minus a uniform random `deviation`.
    pub fn wait(&mut self, ticks: u32, deviation: u32) -> &mut Self {
        self.add(Kind::Wait { ticks, deviation })
    }

    /// A leaf that writes `value` to blackboard key `slot` (`Value::None` clears it) and
    /// succeeds; it fails when the value's kind is not the key's.
    pub fn set_key(&mut self, slot: u16, value: Value) -> &mut Self {
        self.add(Kind::SetKey { slot, value })
    }

    /// A leaf that succeeds at once.
    pub fn succeed(&mut self) -> &mut Self {
        self.add(Kind::Succeed)
    }

    /// A leaf that fails at once.
    pub fn fail_leaf(&mut self) -> &mut Self {
        self.add(Kind::Fail)
    }

    /// Attach a service to the innermost open composite: [`Tasks::service`] runs every
    /// `interval` ticks (plus or minus a uniform random `deviation`, at least one) while that
    /// composite is on the running path, and also when it starts if `on_start`. A composite
    /// that finishes and starts again at the next tree tick keeps its schedule (and `on_start`
    /// does not fire again), also when the tree is ticked only every few simulation ticks; one
    /// that was off the running path for a whole tree tick or more starts afresh.
    pub fn service(
        &mut self,
        id: ServiceId,
        interval: u32,
        deviation: u32,
        on_start: bool,
    ) -> &mut Self {
        if self.error.is_some() {
            return self;
        }
        if interval == 0 {
            return self.fail(AiError::InvalidParameter);
        }
        let owner = self
            .open
            .iter()
            .rev()
            .copied()
            .find(|&n| self.nodes[usize::from(n)].kind.is_composite());
        let Some(owner) = owner else {
            return self.fail(AiError::Unbalanced);
        };
        self.services.push((
            owner,
            ServiceDef {
                id,
                interval,
                deviation,
                on_start,
            },
        ));
        self
    }

    /// Name the most recently added node (shown by [`BehaviorTree::inspect`]).
    pub fn name(&mut self, name: &str) -> &mut Self {
        if self.error.is_some() {
            return self;
        }
        let start = self.names.len() as u32;
        self.names.push_str(name);
        if let Some(last) = self.nodes.last_mut() {
            last.name_start = start;
            last.name_len = name.len() as u32;
        }
        self
    }

    /// Insert a copy of `tree` here, as if its nodes had been added one by one.
    pub fn subtree(&mut self, tree: &BehaviorTree) -> &mut Self {
        // A built tree always has a root.
        self.inline(tree, 0);
        self
    }

    fn inline(&mut self, tree: &BehaviorTree, id: usize) {
        let n = tree.nodes[id];
        let kind = match n.kind {
            Kind::WeightedSelector { start, len } => {
                let s = start as usize;
                let w = tree.weights[s..s + usize::from(len)].to_vec();
                let new_start = self.weights.len() as u32;
                self.weights.extend_from_slice(&w);
                Kind::WeightedSelector {
                    start: new_start,
                    len,
                }
            }
            other => other,
        };
        self.add(kind);
        if n.name_len > 0 {
            self.name(tree.name(NodeId(id as u16)));
        }
        if self.error.is_some() {
            return;
        }
        let me = (self.nodes.len() - 1) as u16;
        for s in &tree.services
            [n.service_start as usize..n.service_start as usize + usize::from(n.service_count)]
        {
            self.services.push((me, *s));
        }
        for p in 0..n.child_count {
            self.inline(tree, tree.child(id, p));
        }
        if n.kind.is_composite() {
            self.end();
        }
    }

    /// Check the tree and freeze it.
    ///
    /// # Errors
    /// The first error met while building, or: [`AiError::Unbalanced`] for an empty tree or
    /// nodes still open; [`AiError::InvalidParameter`] for a simple parallel without exactly two
    /// children, a weight list that does not match the children, or a parallel policy above
    /// the child count; [`AiError::InvalidAbort`] for a lower-priority abort whose branch is not
    /// a child of a selector. [`AiError::TooLarge`] past 256 levels of nesting or 65535
    /// services on a single composite.
    #[allow(clippy::too_many_lines)]
    pub fn build(&self) -> Result<BehaviorTree, AiError> {
        if let Some(e) = self.error {
            return Err(e);
        }
        if self.nodes.is_empty() {
            return Err(AiError::Unbalanced);
        }
        if let Some(&top) = self.open.last() {
            let n = self.nodes[usize::from(top)];
            return Err(if n.kind.is_decorator() && n.children == 0 {
                AiError::MissingChild {
                    node: u32::from(top),
                }
            } else {
                AiError::Unbalanced
            });
        }
        let count = self.nodes.len();
        // Children lists: preorder means each parent's children appear in authored order.
        let mut first_child = vec![0u32; count];
        let mut children = Vec::with_capacity(count.saturating_sub(1));
        let mut fill = vec![0u32; count];
        let mut running = 0u32;
        for (i, n) in self.nodes.iter().enumerate() {
            first_child[i] = running;
            running += u32::from(n.children);
        }
        children.resize(running as usize, 0u16);
        for (i, n) in self.nodes.iter().enumerate().skip(1) {
            let p = usize::from(n.parent);
            children[(first_child[p] + fill[p]) as usize] = i as u16;
            fill[p] += 1;
        }
        let mut services: Vec<(u16, ServiceDef)> = self.services.clone();
        services.sort_by_key(|(owner, _)| *owner);
        let mut nodes = Vec::with_capacity(count);
        let mut order_len = 0usize;
        let mut service_at = 0usize;
        for (i, b) in self.nodes.iter().enumerate() {
            let depth = if b.parent == NO_PARENT {
                0
            } else {
                let d: u16 = nodes
                    .get(usize::from(b.parent))
                    .map_or(0, |p: &Node| p.depth + 1);
                if d > MAX_DEPTH {
                    return Err(AiError::TooLarge);
                }
                d
            };
            let node_err = i as u32;
            match b.kind {
                Kind::SimpleParallel { .. } if b.children != 2 => {
                    return Err(AiError::InvalidParameter);
                }
                Kind::WeightedSelector { len, .. } if len != b.children => {
                    return Err(AiError::InvalidParameter);
                }
                Kind::Parallel { success, failure } => {
                    for p in [success, failure] {
                        if let ParallelPolicy::AtLeast(k) = p
                            && (k == 0 || k > b.children)
                        {
                            return Err(AiError::InvalidParameter);
                        }
                    }
                }
                Kind::Guard { abort, .. } | Kind::Cooldown { abort, .. } if abort.lower() => {
                    // Climb the decorator chain to the composite this branch belongs to.
                    let mut parent = b.parent;
                    while parent != NO_PARENT && self.nodes[usize::from(parent)].kind.is_decorator()
                    {
                        parent = self.nodes[usize::from(parent)].parent;
                    }
                    if parent == NO_PARENT
                        || !self.nodes[usize::from(parent)].kind.is_selector_like()
                    {
                        return Err(AiError::InvalidAbort { node: node_err });
                    }
                }
                _ => {}
            }
            let service_start = service_at;
            while service_at < services.len() && usize::from(services[service_at].0) == i {
                service_at += 1;
            }
            let order_start = order_len;
            if b.kind.is_shuffled() {
                order_len += usize::from(b.children);
            }
            nodes.push(Node {
                kind: b.kind,
                parent: b.parent,
                depth,
                first_child: first_child[i],
                child_count: b.children,
                order_start: order_start as u32,
                service_start: service_start as u32,
                service_count: u16::try_from(service_at - service_start)
                    .map_err(|_| AiError::TooLarge)?,
                name_start: b.name_start,
                name_len: b.name_len,
            });
        }
        Ok(BehaviorTree {
            nodes,
            children,
            weights: self.weights.clone(),
            services: services.into_iter().map(|(_, s)| s).collect(),
            names: self.names.clone(),
            order_len,
        })
    }
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use renew_rng::{Rng, Seed, StreamId};

    use super::*;
    use crate::{
        BlackboardSchema, Blackboards, BoardId, ConditionId, Conditions, EntityId, Key,
        KeyCondition, Scope,
    };

    #[derive(Default)]
    struct Game {
        status: [Option<Status>; 8],
        conditions: [bool; 8],
        log: Vec<(&'static str, u32, u64)>,
        services: Vec<(u32, u64)>,
    }

    impl Conditions for Game {
        fn condition(&mut self, c: ConditionId, _: &mut Context<'_>) -> bool {
            self.conditions[c.0 as usize]
        }
    }

    impl Tasks for Game {
        fn run(&mut self, task: TaskId, call: &mut TaskCall, ctx: &mut Context<'_>) -> Status {
            self.log
                .push((if call.first { "start" } else { "run" }, task.0, ctx.tick));
            call.memory[0] += 1;
            self.status[task.0 as usize].unwrap_or(Status::Running)
        }
        fn abort(&mut self, task: TaskId, _: &mut TaskCall, ctx: &mut Context<'_>) {
            self.log.push(("abort", task.0, ctx.tick));
        }
        fn service(&mut self, s: ServiceId, ctx: &mut Context<'_>) {
            self.services.push((s.0, ctx.tick));
        }
    }

    struct World {
        boards: Blackboards,
        agent: BoardId,
        flag: Key<bool>,
        target: Key<EntityId>,
        rng: Rng,
        tick: u64,
    }

    impl World {
        fn new() -> Self {
            let mut schema = BlackboardSchema::new();
            let flag = schema.add::<bool>("flag", Scope::Agent).unwrap();
            let target = schema.add::<EntityId>("target", Scope::Agent).unwrap();
            let mut boards = Blackboards::new(schema);
            let agent = boards.add_agent();
            World {
                boards,
                agent,
                flag,
                target,
                rng: Rng::new(Seed::from_u64(7), StreamId::from_name("bt")),
                tick: 0,
            }
        }

        fn tick(&mut self, tree: &BehaviorTree, inst: &mut BtInstance, game: &mut Game) -> Status {
            self.tick += 1;
            let mut ctx = Context::new(&mut self.boards, self.agent, &mut self.rng, self.tick);
            tree.tick(inst, game, &mut ctx)
        }
    }

    fn events(game: &Game) -> Vec<(&'static str, u32)> {
        game.log.iter().map(|&(e, t, _)| (e, t)).collect()
    }

    #[test]
    fn sequence_resumes_running_child_and_selector_falls_through() {
        let tree = TreeBuilder::new()
            .selector()
            .sequence()
            .task(TaskId(0))
            .task(TaskId(1))
            .end()
            .task(TaskId(2))
            .end()
            .build()
            .unwrap();
        let mut w = World::new();
        let mut inst = tree.instance();
        let mut game = Game::default();
        game.status[0] = Some(Status::Success);
        assert_eq!(w.tick(&tree, &mut inst, &mut game), Status::Running);
        assert_eq!(w.tick(&tree, &mut inst, &mut game), Status::Running);
        // Task 0 is not run again while task 1 is running.
        assert_eq!(events(&game), vec![("start", 0), ("start", 1), ("run", 1)]);
        game.status[1] = Some(Status::Failure);
        game.status[2] = Some(Status::Success);
        assert_eq!(w.tick(&tree, &mut inst, &mut game), Status::Success);
        assert_eq!(game.log.last().map(|e| (e.0, e.1)), Some(("start", 2)));
        assert!(!inst.is_running(NodeId(0)));
        assert_eq!(inst.last_result(NodeId(1)), Some(Status::Failure));
    }

    #[test]
    fn self_abort_fails_the_branch_when_the_key_turns_false() {
        let mut w = World::new();
        let tree = TreeBuilder::new()
            .selector()
            .guard(
                Condition::Key(KeyCondition::is_set(w.flag)),
                AbortMode::SelfBranch,
                Notify::ResultChange,
            )
            .task(TaskId(1))
            .task(TaskId(2))
            .end()
            .build()
            .unwrap();
        let mut inst = tree.instance();
        let mut game = Game::default();
        w.boards.set(w.agent, w.flag, true);
        w.tick(&tree, &mut inst, &mut game);
        w.tick(&tree, &mut inst, &mut game);
        w.boards.set(w.agent, w.flag, false);
        w.tick(&tree, &mut inst, &mut game);
        assert_eq!(
            events(&game),
            vec![("start", 1), ("run", 1), ("abort", 1), ("start", 2)]
        );
    }

    #[test]
    fn guard_without_abort_does_not_interrupt() {
        let mut w = World::new();
        let tree = TreeBuilder::new()
            .guard(
                Condition::Key(KeyCondition::is_set(w.flag)),
                AbortMode::None,
                Notify::ResultChange,
            )
            .task(TaskId(1))
            .build()
            .unwrap();
        let mut inst = tree.instance();
        let mut game = Game::default();
        w.boards.set(w.agent, w.flag, true);
        w.tick(&tree, &mut inst, &mut game);
        w.boards.set(w.agent, w.flag, false);
        assert_eq!(w.tick(&tree, &mut inst, &mut game), Status::Running);
        assert_eq!(events(&game), vec![("start", 1), ("run", 1)]);
    }

    #[test]
    fn lower_priority_abort_takes_over_from_a_later_branch() {
        let mut w = World::new();
        let tree = TreeBuilder::new()
            .selector()
            .guard(
                Condition::Key(KeyCondition::is_set(w.flag)),
                AbortMode::LowerPriority,
                Notify::ResultChange,
            )
            .task(TaskId(1))
            .task(TaskId(2))
            .end()
            .build()
            .unwrap();
        let mut inst = tree.instance();
        let mut game = Game::default();
        w.tick(&tree, &mut inst, &mut game);
        w.tick(&tree, &mut inst, &mut game);
        assert_eq!(events(&game), vec![("start", 2), ("run", 2)]);
        w.boards.set(w.agent, w.flag, true);
        w.tick(&tree, &mut inst, &mut game);
        assert_eq!(
            events(&game)[2..],
            [("abort", 2), ("start", 1)],
            "the higher-priority branch takes over on the next tick"
        );
        // LowerPriority does not abort the guarded branch itself.
        w.boards.set(w.agent, w.flag, false);
        w.tick(&tree, &mut inst, &mut game);
        assert_eq!(game.log.last().map(|e| (e.0, e.1)), Some(("run", 1)));
    }

    #[test]
    fn both_mode_with_value_change_restarts_on_a_new_target() {
        let mut w = World::new();
        let tree = TreeBuilder::new()
            .selector()
            .guard(
                Condition::Key(KeyCondition::is_set(w.target)),
                AbortMode::Both,
                Notify::ValueChange,
            )
            .task(TaskId(1))
            .task(TaskId(2))
            .end()
            .build()
            .unwrap();
        let mut inst = tree.instance();
        let mut game = Game::default();
        w.tick(&tree, &mut inst, &mut game);
        w.boards.set(w.agent, w.target, EntityId(5));
        w.tick(&tree, &mut inst, &mut game);
        w.tick(&tree, &mut inst, &mut game);
        w.boards.set(w.agent, w.target, EntityId(6));
        w.tick(&tree, &mut inst, &mut game);
        w.boards.clear(w.agent, w.target);
        w.tick(&tree, &mut inst, &mut game);
        assert_eq!(
            events(&game),
            vec![
                ("start", 2),
                ("abort", 2),
                ("start", 1),
                ("run", 1),
                ("abort", 1),
                ("start", 1),
                ("abort", 1),
                ("start", 2),
            ]
        );
    }

    #[test]
    fn game_condition_lower_priority_is_checked_every_tick() {
        let mut w = World::new();
        let tree = TreeBuilder::new()
            .selector()
            .guard(
                Condition::Game(ConditionId(3)),
                AbortMode::LowerPriority,
                Notify::ResultChange,
            )
            .task(TaskId(1))
            .task(TaskId(2))
            .end()
            .build()
            .unwrap();
        let mut inst = tree.instance();
        let mut game = Game::default();
        w.tick(&tree, &mut inst, &mut game);
        game.conditions[3] = true;
        w.tick(&tree, &mut inst, &mut game);
        assert_eq!(
            events(&game),
            vec![("start", 2), ("abort", 2), ("start", 1)]
        );
    }

    #[test]
    fn lower_priority_abort_needs_a_selector_parent() {
        let err = TreeBuilder::new()
            .sequence()
            .guard(
                Condition::Game(ConditionId(0)),
                AbortMode::LowerPriority,
                Notify::ResultChange,
            )
            .task(TaskId(1))
            .task(TaskId(2))
            .end()
            .build();
        assert_eq!(err, Err(AiError::InvalidAbort { node: 1 }));
        // Through a decorator chain to a selector is fine.
        assert!(
            TreeBuilder::new()
                .selector()
                .inverter()
                .guard(
                    Condition::Game(ConditionId(0)),
                    AbortMode::Both,
                    Notify::ResultChange,
                )
                .task(TaskId(1))
                .task(TaskId(2))
                .end()
                .build()
                .is_ok()
        );
    }

    #[test]
    fn builder_reports_structure_errors() {
        assert_eq!(
            TreeBuilder::new().sequence().end().build(),
            Err(AiError::EmptyComposite { node: 0 })
        );
        assert_eq!(
            TreeBuilder::new().sequence().inverter().end().build(),
            Err(AiError::MissingChild { node: 1 })
        );
        assert_eq!(
            TreeBuilder::new().sequence().task(TaskId(0)).build(),
            Err(AiError::Unbalanced)
        );
        assert_eq!(
            TreeBuilder::new().task(TaskId(0)).task(TaskId(1)).build(),
            Err(AiError::Unbalanced)
        );
        assert_eq!(
            TreeBuilder::new()
                .parallel(ParallelPolicy::AtLeast(3), ParallelPolicy::One)
                .succeed()
                .succeed()
                .end()
                .build(),
            Err(AiError::InvalidParameter)
        );
        assert_eq!(
            TreeBuilder::new()
                .weighted_selector(&[Fixed::ONE])
                .succeed()
                .succeed()
                .end()
                .build(),
            Err(AiError::InvalidParameter)
        );
    }

    fn parallel_tree(success: ParallelPolicy, failure: ParallelPolicy) -> BehaviorTree {
        TreeBuilder::new()
            .parallel(success, failure)
            .task(TaskId(0))
            .task(TaskId(1))
            .task(TaskId(2))
            .end()
            .build()
            .unwrap()
    }

    #[test]
    fn parallel_policies() {
        // Succeed on one: the first success ends it and aborts the others.
        let tree = parallel_tree(ParallelPolicy::One, ParallelPolicy::All);
        let mut w = World::new();
        let mut inst = tree.instance();
        let mut game = Game::default();
        assert_eq!(w.tick(&tree, &mut inst, &mut game), Status::Running);
        game.status[1] = Some(Status::Success);
        assert_eq!(w.tick(&tree, &mut inst, &mut game), Status::Success);
        let tail: Vec<_> = events(&game)[3..].to_vec();
        assert_eq!(
            tail,
            vec![("run", 0), ("run", 1), ("abort", 0), ("abort", 2)]
        );

        // Fail on one beats succeed on all.
        let tree = parallel_tree(ParallelPolicy::All, ParallelPolicy::One);
        let mut inst = tree.instance();
        let mut game = Game::default();
        game.status[0] = Some(Status::Success);
        game.status[2] = Some(Status::Failure);
        assert_eq!(w.tick(&tree, &mut inst, &mut game), Status::Failure);
        assert_eq!(game.log.last().map(|e| (e.0, e.1)), Some(("abort", 1)));

        // Finished children are not run again while the others continue.
        let tree = parallel_tree(ParallelPolicy::All, ParallelPolicy::All);
        let mut inst = tree.instance();
        let mut game = Game::default();
        game.status[0] = Some(Status::Success);
        game.status[2] = Some(Status::Failure);
        assert_eq!(w.tick(&tree, &mut inst, &mut game), Status::Running);
        assert_eq!(w.tick(&tree, &mut inst, &mut game), Status::Running);
        assert_eq!(
            events(&game),
            vec![("start", 0), ("start", 1), ("start", 2), ("run", 1)]
        );
        // Every child done, neither policy met: failure.
        game.status[1] = Some(Status::Success);
        assert_eq!(w.tick(&tree, &mut inst, &mut game), Status::Failure);

        // At least two successes.
        let tree = parallel_tree(ParallelPolicy::AtLeast(2), ParallelPolicy::All);
        let mut inst = tree.instance();
        let mut game = Game::default();
        game.status[0] = Some(Status::Success);
        game.status[1] = Some(Status::Success);
        assert_eq!(w.tick(&tree, &mut inst, &mut game), Status::Success);
        assert!(!events(&game).contains(&("start", 2)));
    }

    #[test]
    fn simple_parallel_restarts_background_and_ends_with_main() {
        let tree = TreeBuilder::new()
            .simple_parallel(false)
            .task(TaskId(0))
            .task(TaskId(1))
            .end()
            .build()
            .unwrap();
        let mut w = World::new();
        let mut inst = tree.instance();
        let mut game = Game::default();
        game.status[1] = Some(Status::Success);
        w.tick(&tree, &mut inst, &mut game);
        w.tick(&tree, &mut inst, &mut game);
        assert_eq!(
            events(&game),
            vec![("start", 0), ("start", 1), ("run", 0), ("start", 1)]
        );
        game.status[0] = Some(Status::Failure);
        assert_eq!(w.tick(&tree, &mut inst, &mut game), Status::Failure);
    }

    #[test]
    fn cooldown_and_timeout_count_ticks() {
        let tree = TreeBuilder::new()
            .selector()
            .cooldown(3, AbortMode::None)
            .task(TaskId(0))
            .task(TaskId(1))
            .end()
            .build()
            .unwrap();
        let mut w = World::new();
        let mut inst = tree.instance();
        let mut game = Game::default();
        game.status[0] = Some(Status::Success);
        game.status[1] = Some(Status::Success);
        let ran: Vec<u32> = (0..8)
            .map(|_| {
                w.tick(&tree, &mut inst, &mut game);
                game.log.last().map_or(9, |e| e.1)
            })
            .collect();
        // Ticks 1..8: task 0 at 1, cooling at 2, 3, 4 (ready at 1 + 3 = 4), so again at 4.
        assert_eq!(ran, vec![0, 1, 1, 0, 1, 1, 0, 1]);

        let tree = TreeBuilder::new()
            .timeout(3)
            .task(TaskId(0))
            .build()
            .unwrap();
        let mut w = World::new();
        let mut inst = tree.instance();
        let mut game = Game::default();
        let results: Vec<Status> = (0..4)
            .map(|_| w.tick(&tree, &mut inst, &mut game))
            .collect();
        assert_eq!(
            results,
            vec![
                Status::Running,
                Status::Running,
                Status::Running,
                Status::Failure
            ]
        );
        assert_eq!(game.log.last().map(|e| e.0), Some("abort"));
    }

    #[test]
    fn cooldown_end_aborts_lower_priority() {
        let tree = TreeBuilder::new()
            .selector()
            .cooldown(2, AbortMode::LowerPriority)
            .task(TaskId(0))
            .task(TaskId(1))
            .end()
            .build()
            .unwrap();
        let mut w = World::new();
        let mut inst = tree.instance();
        let mut game = Game::default();
        game.status[0] = Some(Status::Success);
        // Tick 1: task 0 succeeds, cooldown until 3. Tick 2: task 1 starts and keeps running.
        // Tick 3: the cooldown is over, task 1 is aborted and task 0 runs.
        for _ in 0..3 {
            w.tick(&tree, &mut inst, &mut game);
        }
        assert_eq!(
            events(&game),
            vec![("start", 0), ("start", 1), ("abort", 1), ("start", 0)]
        );
    }

    #[test]
    fn repeat_and_retry_start_one_iteration_per_tick() {
        let tree = TreeBuilder::new()
            .repeat(3)
            .task(TaskId(0))
            .build()
            .unwrap();
        let mut w = World::new();
        let mut inst = tree.instance();
        let mut game = Game::default();
        game.status[0] = Some(Status::Success);
        let results: Vec<Status> = (0..4)
            .map(|_| w.tick(&tree, &mut inst, &mut game))
            .collect();
        assert_eq!(
            results,
            vec![
                Status::Running,
                Status::Running,
                Status::Success,
                Status::Running
            ]
        );
        let tree = TreeBuilder::new().retry(2).task(TaskId(0)).build().unwrap();
        let mut inst = tree.instance();
        game.status[0] = Some(Status::Failure);
        let results: Vec<Status> = (0..2)
            .map(|_| w.tick(&tree, &mut inst, &mut game))
            .collect();
        assert_eq!(results, vec![Status::Running, Status::Failure]);
    }

    #[test]
    fn services_run_at_their_interval_while_the_branch_is_active() {
        let tree = TreeBuilder::new()
            .sequence()
            .service(ServiceId(4), 3, 0, true)
            .task(TaskId(0))
            .end()
            .build()
            .unwrap();
        let mut w = World::new();
        let mut inst = tree.instance();
        let mut game = Game::default();
        for _ in 0..7 {
            w.tick(&tree, &mut inst, &mut game);
        }
        assert_eq!(game.services, vec![(4, 1), (4, 4), (4, 7)]);
    }

    #[test]
    fn services_keep_their_schedule_on_a_branch_that_restarts_every_tick() {
        for (on_start, expected) in [(false, vec![4, 7, 10]), (true, vec![1, 4, 7, 10])] {
            let tree = TreeBuilder::new()
                .sequence()
                .service(ServiceId(2), 3, 0, on_start)
                .task(TaskId(0))
                .end()
                .build()
                .unwrap();
            let mut w = World::new();
            let mut inst = tree.instance();
            let mut game = Game::default();
            game.status[0] = Some(Status::Success);
            for _ in 0..10 {
                assert_eq!(w.tick(&tree, &mut inst, &mut game), Status::Success);
            }
            let ticks: Vec<u64> = game.services.iter().map(|s| s.1).collect();
            assert_eq!(ticks, expected, "on_start {on_start}");
        }
        // Weights whose sum overflows are refused.
        let huge = Fixed::from_bits(i64::MAX / 2 + 1);
        assert_eq!(
            TreeBuilder::new()
                .weighted_selector(&[huge, huge])
                .succeed()
                .succeed()
                .end()
                .build(),
            Err(AiError::InvalidParameter)
        );
    }

    #[test]
    fn wait_and_set_key() {
        let mut w = World::new();
        let tree = TreeBuilder::new()
            .sequence()
            .wait(2, 0)
            .set_key(w.flag.slot(), Value::Bool(true))
            .end()
            .build()
            .unwrap();
        let mut inst = tree.instance();
        let mut game = Game::default();
        assert_eq!(w.tick(&tree, &mut inst, &mut game), Status::Running);
        assert_eq!(w.tick(&tree, &mut inst, &mut game), Status::Running);
        assert_eq!(w.tick(&tree, &mut inst, &mut game), Status::Success);
        assert_eq!(w.boards.get(w.agent, w.flag), Some(true));
        // The wrong kind for the key fails.
        let tree = TreeBuilder::new()
            .set_key(w.flag.slot(), Value::Int(3))
            .build()
            .unwrap();
        let mut inst = tree.instance();
        assert_eq!(w.tick(&tree, &mut inst, &mut game), Status::Failure);
    }

    #[test]
    fn weighted_selector_prefers_heavier_children() {
        let tree = TreeBuilder::new()
            .weighted_selector(&[Fixed::from_int(3), Fixed::ONE, Fixed::ZERO])
            .task(TaskId(0))
            .task(TaskId(1))
            .task(TaskId(2))
            .end()
            .build()
            .unwrap();
        let mut w = World::new();
        let mut game = Game::default();
        game.status = [Some(Status::Success); 8];
        let mut first = [0u32; 3];
        for _ in 0..4000 {
            let mut inst = tree.instance();
            game.log.clear();
            w.tick(&tree, &mut inst, &mut game);
            first[game.log[0].1 as usize] += 1;
        }
        assert_eq!(first[2], 0, "zero weight is never tried first");
        // Expect 3000 : 1000.
        assert!((2850..3150).contains(&first[0]), "{first:?}");
    }

    #[test]
    fn random_selector_is_deterministic_per_seed() {
        let tree = TreeBuilder::new()
            .random_selector()
            .task(TaskId(0))
            .task(TaskId(1))
            .task(TaskId(2))
            .task(TaskId(3))
            .end()
            .build()
            .unwrap();
        let run = |seed: u64| {
            let mut w = World::new();
            w.rng = Rng::new(Seed::from_u64(seed), StreamId::from_name("bt"));
            let mut game = Game::default();
            game.status = [Some(Status::Failure); 8];
            let mut inst = tree.instance();
            for _ in 0..5 {
                w.tick(&tree, &mut inst, &mut game);
            }
            (events(&game), inst.digest())
        };
        assert_eq!(run(1), run(1));
        assert_ne!(run(1).0, run(2).0);
        // Every child is tried once per pass.
        let (log, _) = run(3);
        let mut pass: Vec<u32> = log[..4].iter().map(|e| e.1).collect();
        pass.sort_unstable();
        assert_eq!(pass, vec![0, 1, 2, 3]);
    }

    #[test]
    fn subtree_inlines_and_inspect_names_nodes() {
        let sub = TreeBuilder::new()
            .sequence()
            .name("attack")
            .service(ServiceId(1), 2, 0, false)
            .task(TaskId(0))
            .name("swing")
            .end()
            .build()
            .unwrap();
        let tree = TreeBuilder::new()
            .selector()
            .subtree(&sub)
            .task(TaskId(1))
            .end()
            .build()
            .unwrap();
        assert_eq!(tree.node_count(), 4);
        assert_eq!(tree.name(NodeId(1)), "attack");
        assert_eq!(tree.name(NodeId(2)), "swing");
        assert_eq!(tree.name(NodeId(3)), "task");
        let mut w = World::new();
        let mut inst = tree.instance();
        let mut game = Game::default();
        w.tick(&tree, &mut inst, &mut game);
        let mut snap = DebugSnapshot::new();
        tree.inspect(&inst, w.tick, &mut snap);
        let text = snap.to_string();
        assert!(
            text.contains(
                "    * node 2 swing [Running]
    node 3 task"
            ),
            "{text}"
        );
        assert_eq!(tree.services.len(), 1);
        assert_eq!(tree.nodes[1].service_count, 1);
    }

    /// Review M1: a tree ticked every second simulation tick still runs its services at their
    /// interval on a branch that finishes and starts again at every tree tick.
    #[test]
    fn services_keep_their_interval_when_the_tree_is_ticked_at_an_interval() {
        for (on_start, expected) in [(false, vec![6, 10, 14, 18]), (true, vec![2, 6, 10, 14, 18])] {
            let tree = TreeBuilder::new()
                .sequence()
                .service(ServiceId(0), 3, 0, on_start)
                .task(TaskId(0))
                .end()
                .build()
                .unwrap();
            let mut w = World::new();
            let mut inst = tree.instance();
            let mut game = Game::default();
            game.status[0] = Some(Status::Success);
            for tick in (2..=20).step_by(2) {
                w.tick = tick - 1;
                w.tick(&tree, &mut inst, &mut game);
            }
            let ticks: Vec<u64> = game.services.iter().map(|s| s.1).collect();
            assert_eq!(ticks, expected, "on_start {on_start}");
        }
    }

    /// Review m1: a lower-priority takeover whose branch cannot start (a guard further down
    /// fails) leaves the running branch alone, and takes over once the branch can start.
    #[test]
    fn a_blocked_lower_priority_takeover_leaves_the_running_branch_alone() {
        let mut schema = BlackboardSchema::new();
        let flag = schema.add::<bool>("flag", Scope::Agent).unwrap();
        let flag2 = schema.add::<bool>("flag2", Scope::Agent).unwrap();
        let mut w = World::new();
        w.boards = Blackboards::new(schema);
        w.agent = w.boards.add_agent();
        let tree = TreeBuilder::new()
            .selector()
            .guard(
                Condition::Key(KeyCondition::is_set(flag)),
                AbortMode::LowerPriority,
                Notify::ResultChange,
            )
            .sequence()
            .guard(
                Condition::Key(KeyCondition::is_set(flag2)),
                AbortMode::None,
                Notify::ResultChange,
            )
            .task(TaskId(1))
            .end()
            .task(TaskId(2))
            .end()
            .build()
            .unwrap();
        let mut inst = tree.instance();
        let mut game = Game::default();
        w.tick(&tree, &mut inst, &mut game);
        w.tick(&tree, &mut inst, &mut game);
        w.boards.set(w.agent, flag, true);
        w.tick(&tree, &mut inst, &mut game);
        assert_eq!(
            events(&game),
            vec![("start", 2), ("run", 2), ("run", 2)],
            "task 2 keeps running: the higher branch cannot start"
        );
        // Once the deeper guard passes, the pending takeover happens.
        w.boards.set(w.agent, flag2, true);
        w.tick(&tree, &mut inst, &mut game);
        assert_eq!(events(&game)[3..], [("abort", 2), ("start", 1)]);
        // And a takeover still pending is dropped if the observed condition goes false again.
        let mut inst = tree.instance();
        let mut game = Game::default();
        w.boards.set(w.agent, flag, false);
        w.boards.set(w.agent, flag2, false);
        w.tick(&tree, &mut inst, &mut game);
        w.boards.set(w.agent, flag, true);
        w.tick(&tree, &mut inst, &mut game);
        w.boards.set(w.agent, flag, false);
        w.tick(&tree, &mut inst, &mut game);
        w.boards.set(w.agent, flag2, true);
        w.tick(&tree, &mut inst, &mut game);
        assert!(events(&game).iter().all(|e| e.1 == 2 && e.0 != "abort"));
    }

    #[test]
    fn copied_subtrees_preserve_weights_services_and_debug_names() {
        let subtree = TreeBuilder::new()
            .weighted_selector(&[Fixed::ONE, Fixed::ZERO])
            .service(ServiceId(0), 3, 0, true)
            .succeed()
            .name("chosen")
            .fail_leaf()
            .end()
            .build()
            .unwrap();
        let tree = TreeBuilder::new()
            .sequence()
            .subtree(&subtree)
            .random_sequence()
            .succeed()
            .succeed()
            .end()
            .parallel(ParallelPolicy::All, ParallelPolicy::One)
            .succeed()
            .succeed()
            .end()
            .wait(5, 0)
            .random_selector()
            .set_key(0, Value::Bool(true))
            .end()
            .guard(
                Condition::Game(ConditionId(0)),
                AbortMode::None,
                Notify::ResultChange,
            )
            .timeout(2)
            .cooldown(1, AbortMode::None)
            .repeat(1)
            .retry(1)
            .inverter()
            .force_success()
            .force_failure()
            .simple_parallel(false)
            .succeed()
            .succeed()
            .end()
            .end()
            .build()
            .unwrap();
        assert_eq!(tree.children(NodeId(1)), &[2, 3]);
        assert_eq!(tree.parent(NodeId(2)), Some(NodeId(1)));
        assert_eq!(tree.parent(NodeId(0)), None);
        assert_eq!(tree.children(NodeId(u16::MAX)), []);
        assert_eq!(tree.name(NodeId(u16::MAX)), "");
        let mut inst = subtree.instance();
        let mut game = Game::default();
        let mut w = World::new();
        assert_eq!(w.tick(&tree, &mut inst, &mut game), Status::Running);
        assert_eq!(inst.status(), Some(Status::Running));
        assert_eq!(inst.last_result(NodeId(2)), Some(Status::Success));
        assert_eq!(game.services, vec![(0, 1)]);
        let mut debug = DebugSnapshot::new();
        tree.inspect(&inst, 1, &mut debug);
        assert_eq!(debug.len(), tree.node_count());
        assert_eq!(debug.name(&debug.lines()[2]), "chosen");
        assert_eq!(debug.lines()[2].value, Fixed::ONE);
        assert_eq!(debug.lines()[3].value, Fixed::ZERO);
        assert_eq!(
            result_of(result_code(Status::Running)),
            Some(Status::Running)
        );
    }

    #[test]
    fn decorators_pass_running_and_transform_terminal_statuses() {
        let mut w = World::new();
        let mut game = Game::default();
        for (tree, end, want) in [
            (
                TreeBuilder::new().inverter().task(TaskId(1)).build(),
                Status::Success,
                Status::Failure,
            ),
            (
                TreeBuilder::new().inverter().task(TaskId(1)).build(),
                Status::Failure,
                Status::Success,
            ),
            (
                TreeBuilder::new().force_success().task(TaskId(1)).build(),
                Status::Failure,
                Status::Success,
            ),
            (
                TreeBuilder::new().force_failure().task(TaskId(1)).build(),
                Status::Success,
                Status::Failure,
            ),
            (
                TreeBuilder::new().retry(3).task(TaskId(1)).build(),
                Status::Success,
                Status::Success,
            ),
            (
                TreeBuilder::new().repeat(3).task(TaskId(1)).build(),
                Status::Failure,
                Status::Failure,
            ),
        ] {
            let tree = tree.unwrap();
            let mut inst = tree.instance();
            game.status[1] = None;
            assert_eq!(w.tick(&tree, &mut inst, &mut game), Status::Running);
            game.status[1] = Some(end);
            assert_eq!(w.tick(&tree, &mut inst, &mut game), want);
        }
    }

    #[test]
    fn background_finishes_after_main_and_abort_resets_instances() {
        let mut w = World::new();
        let tree = TreeBuilder::new()
            .simple_parallel(true)
            .task(TaskId(1))
            .task(TaskId(2))
            .end()
            .build()
            .unwrap();
        let mut inst = tree.instance();
        let mut game = Game::default();
        assert_eq!(w.tick(&tree, &mut inst, &mut game), Status::Running);
        game.status[1] = Some(Status::Success);
        assert_eq!(w.tick(&tree, &mut inst, &mut game), Status::Running);
        game.status[2] = Some(Status::Failure);
        assert_eq!(w.tick(&tree, &mut inst, &mut game), Status::Success);
        assert_eq!(game.log.iter().filter(|e| e.1 == 1).count(), 2);
        game.status[1] = None;
        assert_eq!(w.tick(&tree, &mut inst, &mut game), Status::Running);
        let mut ctx = Context::new(&mut w.boards, w.agent, &mut w.rng, w.tick);
        tree.abort(&mut inst, &mut game, &mut ctx);
        assert!(!inst.is_running(NodeId(0)));
        assert!(game.log.iter().any(|e| e.0 == "abort" && e.1 == 1));
        let other = TreeBuilder::new()
            .selector()
            .fail_leaf()
            .fail_leaf()
            .fail_leaf()
            .end()
            .build()
            .unwrap();
        other.abort(&mut inst, &mut game, &mut ctx);
        assert_eq!(inst.status(), None);
        assert!(!other.can_start(0, &mut inst, &mut game, &mut ctx));
        assert_eq!(other.tick(&mut inst, &mut game, &mut ctx), Status::Failure);
    }

    #[test]
    fn builder_limits_and_early_errors_are_sticky() {
        use AiError::{InvalidAbort, InvalidParameter, MissingChild, TooLarge, Unbalanced};
        let check = |b: &TreeBuilder, err| assert_eq!(b.build().unwrap_err(), err);
        check(&TreeBuilder::new(), Unbalanced);
        check(
            TreeBuilder::new()
                .end()
                .cooldown(1, AbortMode::Both)
                .service(ServiceId(1), 0, 1, true)
                .name("ignored"),
            Unbalanced,
        );
        check(
            TreeBuilder::new().name("before root").inverter(),
            MissingChild { node: 0 },
        );
        check(TreeBuilder::new().timeout(0), InvalidParameter);
        check(
            TreeBuilder::new().cooldown(1, AbortMode::SelfBranch),
            InvalidAbort { node: 0 },
        );
        check(
            TreeBuilder::new().service(ServiceId(0), 0, 0, false),
            InvalidParameter,
        );
        check(
            TreeBuilder::new().service(ServiceId(0), 1, 0, false),
            Unbalanced,
        );
        check(
            TreeBuilder::new().simple_parallel(true).succeed().end(),
            InvalidParameter,
        );
        let leaf = TreeBuilder::new().succeed().build().unwrap();
        check(TreeBuilder::new().succeed().subtree(&leaf), Unbalanced);
        check(
            TreeBuilder::new().weighted_selector(&vec![Fixed::ONE; 65536]),
            TooLarge,
        );
        let mut b = TreeBuilder::new();
        for _ in 0..=MAX_DEPTH {
            b.inverter();
        }
        check(b.succeed(), TooLarge);
        let mut b = TreeBuilder::new();
        b.sequence();
        for _ in 0..u16::MAX {
            b.succeed();
        }
        check(&b, TooLarge);
    }

    #[test]
    fn secondary_guard_prevents_reentry_when_the_observer_turns_true() {
        let tree = TreeBuilder::new()
            .selector()
            .guard(
                Condition::Game(ConditionId(0)),
                AbortMode::LowerPriority,
                Notify::ResultChange,
            )
            .guard(
                Condition::Game(ConditionId(1)),
                AbortMode::None,
                Notify::ResultChange,
            )
            .task(TaskId(1))
            .task(TaskId(2))
            .end()
            .build()
            .unwrap();
        let mut world = World::new();
        let mut game = Game::default();
        let mut inst = tree.instance();
        let mut ctx = Context::new(&mut world.boards, world.agent, &mut world.rng, 1);
        assert_eq!(tree.tick(&mut inst, &mut game, &mut ctx), Status::Running);
        game.conditions[0] = true;
        ctx.tick = 2;
        for _ in 0..2 {
            assert_eq!(tree.tick(&mut inst, &mut game, &mut ctx), Status::Running);
        }
        assert_eq!(events(&game), vec![("start", 2), ("run", 2), ("run", 2)]);
        game.conditions[1] = true;
        ctx.tick = 3;
        assert_eq!(tree.tick(&mut inst, &mut game, &mut ctx), Status::Running);
        assert_eq!(game.log.last(), Some(&("start", 1, 3)));
    }

    #[test]
    fn excessive_services_on_one_composite_do_not_wrap_its_count() {
        let mut b = TreeBuilder::new();
        b.sequence();
        for _ in 0..=u16::MAX {
            b.service(ServiceId(0), 1, 0, false);
        }
        let result = b.succeed().end().build();
        assert_eq!(result.err(), Some(AiError::TooLarge));
    }

    #[test]
    fn a_blocked_observer_waits_for_the_inner_cooldown() {
        let mut w = World::new();
        let mut game = Game::default();
        let tree = TreeBuilder::new()
            .selector()
            .guard(
                Condition::Game(ConditionId(0)),
                AbortMode::LowerPriority,
                Notify::ResultChange,
            )
            .cooldown(5, AbortMode::LowerPriority)
            .succeed()
            .task(TaskId(1))
            .end()
            .build()
            .unwrap();
        let mut inst = tree.instance();
        game.conditions[0] = true;
        assert_eq!(w.tick(&tree, &mut inst, &mut game), Status::Success);
        game.conditions[0] = false;
        assert_eq!(w.tick(&tree, &mut inst, &mut game), Status::Running);
        game.conditions[0] = true;
        assert_eq!(w.tick(&tree, &mut inst, &mut game), Status::Running);
        assert!(game.log.iter().all(|e| e.0 != "abort"));
    }
}
