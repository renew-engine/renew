//! Hierarchical state machines: a shared tree of states with prioritised transitions, and a small
//! per-agent instance holding the active configuration.
//!
//! The semantics are those of UML statecharts, restricted to what a game needs:
//!
//! - **Configuration.** The active configuration is one leaf state and all of its ancestors. A
//!   state with children is composite; entering it continues into its history record or its
//!   initial child, down to a leaf.
//! - **Transitions are external.** A transition from `S` to `T` leaves every active state below the
//!   deepest state that strictly contains both `S` and `T`, innermost first, then enters the states
//!   from there down to `T`, outermost first. A self transition therefore leaves and re-enters its
//!   state, and a transition to an ancestor leaves and re-enters that ancestor.
//! - **Priority.** Inner states win over outer states; within one state, declaration order wins.
//! - **Run to completion per tick.** A tick handles queued events first (in the order posted), then
//!   eventless transitions until none is enabled or the per-tick cap is reached, then calls
//!   `update` on every active state, outermost first.

use renew_fixed::{Digest, Fixed};

use crate::{
    AiError, Condition, Context, DebugKind, DebugSnapshot, EventId, StateHooks, StateId, TaskId,
};

/// Marks "no state" in per-state tables.
const NONE: u16 = u16::MAX;
/// Transitions a tick may take before it stops, unless the builder says otherwise.
const DEFAULT_MAX_TRANSITIONS: u32 = 8;
/// Event queue slots an instance reserves, unless the builder says otherwise.
const DEFAULT_EVENT_CAPACITY: u32 = 8;

/// What a composite state remembers when it is left, and restores when a transition targets it
/// directly.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum History {
    /// No memory: entering the state always continues into its initial child.
    #[default]
    None,
    /// Entering resumes the direct child that was active when the state was last left; that
    /// child then continues by its own history or initial child.
    Shallow,
    /// Entering restores the whole active path below the state, down to the leaf that was
    /// active when it was last left.
    Deep,
}

/// A transition between two states of a [`StateMachine`].
///
/// It is enabled when its source state is active, its event (if any) is the one being handled,
/// the source has been active for at least `after` ticks and its guard (if any) holds. Guards are
/// tested last, so a game condition is only asked about once everything else matches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Transition {
    /// The source state. Any active state can be a source, not only the leaf.
    pub from: StateId,
    /// The target state. A composite target continues by history or initial child to a leaf.
    pub to: StateId,
    /// The event that triggers it, or `None` for a transition checked every tick.
    pub event: Option<EventId>,
    /// A condition that must hold for the transition to fire.
    pub guard: Option<Condition>,
    /// Ticks the source must have been active before the transition can fire (0 = no wait).
    pub after: u32,
    /// An action run by [`StateHooks::transition`] between the exits and the entries.
    pub action: Option<TaskId>,
}

impl Transition {
    /// An eventless, unguarded transition from `from` to `to`, with no wait and no action.
    #[must_use]
    pub const fn new(from: StateId, to: StateId) -> Self {
        Transition {
            from,
            to,
            event: None,
            guard: None,
            after: 0,
            action: None,
        }
    }

    /// The same transition, triggered by `event`.
    #[must_use]
    pub const fn on(mut self, event: EventId) -> Self {
        self.event = Some(event);
        self
    }

    /// The same transition, guarded by `guard`.
    #[must_use]
    pub const fn when(mut self, guard: Condition) -> Self {
        self.guard = Some(guard);
        self
    }

    /// The same transition, enabled only once the source has been active for `ticks` ticks.
    #[must_use]
    pub const fn after(mut self, ticks: u32) -> Self {
        self.after = ticks;
        self
    }

    /// The same transition, running `action` between the exits and the entries.
    #[must_use]
    pub const fn with_action(mut self, action: TaskId) -> Self {
        self.action = Some(action);
        self
    }
}

#[derive(Clone, Debug)]
struct StateDef {
    name: String,
    parent: u16,
}

/// Builds a [`StateMachine`]: declare states (parents before children), then transitions.
///
/// Mistakes are recorded and reported by [`MachineBuilder::build`], so the declaring calls can be
/// chained without checking each one.
#[derive(Clone, Debug)]
pub struct MachineBuilder {
    states: Vec<StateDef>,
    transitions: Vec<Transition>,
    initials: Vec<(StateId, StateId)>,
    histories: Vec<(StateId, History)>,
    initial_root: Option<StateId>,
    max_transitions: u32,
    event_capacity: u32,
    error: Option<AiError>,
}

impl Default for MachineBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl MachineBuilder {
    /// An empty builder: at most 8 transitions per tick and 8 reserved event slots per instance.
    #[must_use]
    pub fn new() -> Self {
        MachineBuilder {
            states: Vec::new(),
            transitions: Vec::new(),
            initials: Vec::new(),
            histories: Vec::new(),
            initial_root: None,
            max_transitions: DEFAULT_MAX_TRANSITIONS,
            event_capacity: DEFAULT_EVENT_CAPACITY,
            error: None,
        }
    }

    fn fail(&mut self, error: AiError) {
        if self.error.is_none() {
            self.error = Some(error);
        }
    }

    /// Add a state under `parent` (or at the top level) and return its id. Ids are dense, in
    /// declaration order. The parent must already exist; a composite's initial child is its
    /// first child unless [`MachineBuilder::initial`] picks another.
    pub fn state(&mut self, name: &str, parent: Option<StateId>) -> StateId {
        if self.states.len() >= usize::from(NONE) {
            self.fail(AiError::TooLarge);
            return StateId(NONE);
        }
        let parent = match parent {
            Some(p) if usize::from(p.0) < self.states.len() => p.0,
            Some(_) => {
                self.fail(AiError::InvalidMachine);
                NONE
            }
            None => NONE,
        };
        let id = StateId(self.states.len() as u16);
        self.states.push(StateDef {
            name: name.to_owned(),
            parent,
        });
        id
    }

    /// Make `child` the initial child of `parent` (it must be a direct child).
    pub fn initial(&mut self, parent: StateId, child: StateId) -> &mut Self {
        self.initials.push((parent, child));
        self
    }

    /// Make `state` (a top-level state) the one the machine starts in. Defaults to the first
    /// top-level state.
    pub fn initial_root(&mut self, state: StateId) -> &mut Self {
        self.initial_root = Some(state);
        self
    }

    /// Give the composite `state` a history mode.
    pub fn history(&mut self, state: StateId, history: History) -> &mut Self {
        self.histories.push((state, history));
        self
    }

    /// Add a transition. Within one source state, earlier transitions have priority.
    pub fn transition(&mut self, transition: Transition) -> &mut Self {
        self.transitions.push(transition);
        self
    }

    /// Cap the transitions one tick may take (events and eventless transitions together), which
    /// stops a cycle of always-enabled transitions from running forever. Default 8.
    pub fn max_transitions_per_tick(&mut self, max: u32) -> &mut Self {
        self.max_transitions = max;
        self
    }

    /// Event queue slots each instance reserves when it is made. Posting more than this grows
    /// the queue. Default 8.
    pub fn event_capacity(&mut self, slots: u32) -> &mut Self {
        self.event_capacity = slots;
        self
    }

    /// Check the declarations and build the machine.
    ///
    /// # Errors
    ///
    /// - [`AiError::TooLarge`] when more than 65535 states were declared.
    /// - [`AiError::InvalidMachine`] when there are no states, or a parent, transition, initial
    ///   setting or history names an unknown state, an initial child is not a direct child of
    ///   its parent, the initial root is not a top-level state, or a leaf state has a history
    ///   mode.
    /// - [`AiError::InvalidParameter`] when the per-tick transition cap is zero.
    pub fn build(&self) -> Result<StateMachine, AiError> {
        if let Some(e) = self.error {
            return Err(e);
        }
        let n = self.states.len();
        if n == 0 {
            return Err(AiError::InvalidMachine);
        }
        if self.max_transitions == 0 {
            return Err(AiError::InvalidParameter);
        }
        let known = |s: StateId| usize::from(s.0) < n;

        let mut nodes: Vec<Node> = Vec::with_capacity(n);
        for def in &self.states {
            let depth = if def.parent == NONE {
                0
            } else {
                nodes
                    .get(usize::from(def.parent))
                    .map_or(0, |p| p.depth + 1)
            };
            nodes.push(Node {
                name: def.name.clone(),
                parent: def.parent,
                depth,
                initial: NONE,
                history: History::None,
                first_transition: 0,
                end_transition: 0,
            });
        }
        // Default initial child: the first child declared (walking backwards, the first wins).
        for (i, def) in self.states.iter().enumerate().rev() {
            if let Some(p) = nodes.get_mut(usize::from(def.parent)) {
                p.initial = i as u16;
            }
        }
        for &(parent, child) in &self.initials {
            if !known(parent) || !known(child) || nodes[usize::from(child.0)].parent != parent.0 {
                return Err(AiError::InvalidMachine);
            }
            nodes[usize::from(parent.0)].initial = child.0;
        }
        for &(state, history) in &self.histories {
            if !known(state) {
                return Err(AiError::InvalidMachine);
            }
            let node = &mut nodes[usize::from(state.0)];
            if node.initial == NONE && history != History::None {
                return Err(AiError::InvalidMachine);
            }
            node.history = history;
        }
        let root = match self.initial_root {
            Some(s) if known(s) && nodes[usize::from(s.0)].parent == NONE => s.0,
            Some(_) => return Err(AiError::InvalidMachine),
            // The first state has no parent: parents are declared before their children.
            None => 0,
        };

        let mut transitions = self.transitions.clone();
        if transitions.iter().any(|t| !known(t.from) || !known(t.to)) {
            return Err(AiError::InvalidMachine);
        }
        // Stable: declaration order survives within each source state.
        transitions.sort_by_key(|t| t.from.0);
        let mut at = 0u32;
        for (i, node) in nodes.iter_mut().enumerate() {
            node.first_transition = at;
            while transitions
                .get(at as usize)
                .is_some_and(|t| usize::from(t.from.0) == i)
            {
                at += 1;
            }
            node.end_transition = at;
        }

        // Tree order: depth first, children in declaration order.
        let mut children: Vec<Vec<u16>> = vec![Vec::new(); n];
        let mut tops = Vec::new();
        for (i, node) in nodes.iter().enumerate() {
            match children.get_mut(usize::from(node.parent)) {
                Some(list) => list.push(i as u16),
                None => tops.push(i as u16),
            }
        }
        let mut order = Vec::with_capacity(n);
        let mut stack: Vec<u16> = tops.iter().rev().copied().collect();
        while let Some(s) = stack.pop() {
            order.push(s);
            stack.extend(children[usize::from(s)].iter().rev().copied());
        }
        let max_depth = nodes.iter().map(|n| n.depth).max().unwrap_or(0);

        Ok(StateMachine {
            nodes,
            transitions,
            order,
            root,
            max_depth,
            max_transitions: self.max_transitions,
            event_capacity: self.event_capacity,
        })
    }
}

#[derive(Clone, Debug)]
struct Node {
    name: String,
    parent: u16,
    depth: u16,
    /// The initial child; `NONE` for a leaf.
    initial: u16,
    history: History,
    first_transition: u32,
    end_transition: u32,
}

/// A hierarchical state machine definition, shared by every agent that runs it.
///
/// Each agent keeps a [`MachineInstance`] made by [`StateMachine::instance`]; every call takes the
/// instance, the game's [`StateHooks`] and the [`Context`].
#[derive(Clone, Debug)]
pub struct StateMachine {
    nodes: Vec<Node>,
    transitions: Vec<Transition>,
    order: Vec<u16>,
    root: u16,
    max_depth: u16,
    max_transitions: u32,
    event_capacity: u32,
}

/// One agent's running state for a [`StateMachine`]: the active path, when each active state was
/// entered, the history records and the queued events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineInstance {
    /// Active states, outermost first.
    active: Vec<StateId>,
    /// Per state: the tick it was last entered.
    entered_at: Vec<u64>,
    /// Per composite state with history: the recorded child (shallow) or leaf (deep).
    history: Vec<u16>,
    /// Posted events not yet handled, oldest first.
    events: Vec<EventId>,
    started: bool,
    /// The tick of the latest call, for debug output only.
    last_tick: u64,
}

impl MachineInstance {
    /// Queue `event` for the next tick. Events are handled in the order posted.
    pub fn post(&mut self, event: EventId) {
        self.events.push(event);
    }

    /// Events posted and not yet handled, oldest first.
    #[must_use]
    pub fn pending(&self) -> &[EventId] {
        &self.events
    }

    /// Drop every queued event.
    pub fn clear_events(&mut self) {
        self.events.clear();
    }

    /// Forget every history record, so composites re-enter their initial children.
    pub fn clear_history(&mut self) {
        self.history.fill(NONE);
    }

    /// True once the machine has entered its first configuration.
    #[must_use]
    pub fn is_started(&self) -> bool {
        self.started
    }

    /// The active leaf state, if the machine has started.
    #[must_use]
    pub fn leaf(&self) -> Option<StateId> {
        self.active.last().copied()
    }

    /// Whether `state` is in the active configuration.
    #[must_use]
    pub fn is_active(&self, state: StateId) -> bool {
        self.active.contains(&state)
    }

    /// The active states, outermost first; the last is the leaf.
    #[must_use]
    pub fn active(&self) -> &[StateId] {
        &self.active
    }

    /// Ticks `state` has been active at `tick`, or `None` when it is not active.
    #[must_use]
    pub fn time_in(&self, state: StateId, tick: u64) -> Option<u64> {
        if !self.is_active(state) {
            return None;
        }
        let entered = self.entered_at.get(usize::from(state.0))?;
        Some(tick.saturating_sub(*entered))
    }

    /// FNV-1a over everything that can change what the machine does next: whether it has
    /// started, the active path with entry ticks, the history records and the queued events.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut d = Digest::new();
        d.write_bool(self.started);
        d.write_len(self.active.len());
        for s in &self.active {
            d.write_u16(s.0);
            d.write_u64(self.entered_at.get(usize::from(s.0)).copied().unwrap_or(0));
        }
        d.write_len(self.history.len());
        for &h in &self.history {
            d.write_u16(h);
        }
        d.write_len(self.events.len());
        for e in &self.events {
            d.write_u32(e.0);
        }
        d.finish()
    }
}

impl StateMachine {
    /// A fresh instance: not started, no history, an empty event queue. Everything it will need
    /// is allocated here.
    #[must_use]
    pub fn instance(&self) -> MachineInstance {
        let n = self.nodes.len();
        MachineInstance {
            active: Vec::with_capacity(usize::from(self.max_depth) + 1),
            entered_at: vec![0; n],
            history: vec![NONE; n],
            events: Vec::with_capacity(self.event_capacity as usize),
            started: false,
            last_tick: 0,
        }
    }

    /// The number of states.
    #[must_use]
    pub fn state_count(&self) -> usize {
        self.nodes.len()
    }

    /// The number of transitions.
    #[must_use]
    pub fn transition_count(&self) -> usize {
        self.transitions.len()
    }

    /// The name `state` was declared with (empty for an unknown state).
    #[must_use]
    pub fn name(&self, state: StateId) -> &str {
        self.node(state.0).map_or("", |n| n.name.as_str())
    }

    /// The state's parent, or `None` for a top-level or unknown state.
    #[must_use]
    pub fn parent(&self, state: StateId) -> Option<StateId> {
        self.node(state.0)
            .filter(|n| n.parent != NONE)
            .map(|n| StateId(n.parent))
    }

    /// The state's nesting depth (0 for a top-level state), or `None` for an unknown state.
    #[must_use]
    pub fn depth(&self, state: StateId) -> Option<u16> {
        self.node(state.0).map(|n| n.depth)
    }

    /// Whether `state` has children.
    #[must_use]
    pub fn is_composite(&self, state: StateId) -> bool {
        self.node(state.0).is_some_and(|n| n.initial != NONE)
    }

    /// The first state declared with `name`.
    #[must_use]
    pub fn find(&self, name: &str) -> Option<StateId> {
        self.nodes
            .iter()
            .position(|n| n.name == name)
            .map(|i| StateId(i as u16))
    }

    /// Enter the initial configuration: the initial top-level state, then initial children (or
    /// history records) down to a leaf, calling `enter` outermost first. Starting a running
    /// instance first stops it (see [`StateMachine::stop`]).
    ///
    /// Here and in [`StateMachine::stop`] and [`StateMachine::tick`], an instance made by a
    /// machine of another shape is replaced by a fresh one of this machine first.
    pub fn start<H: StateHooks>(
        &self,
        inst: &mut MachineInstance,
        hooks: &mut H,
        ctx: &mut Context<'_>,
    ) {
        if !self.fits(inst) {
            *inst = self.instance();
        }
        if inst.started {
            self.stop(inst, hooks, ctx);
        }
        inst.started = true;
        inst.last_tick = ctx.tick;
        self.enter_chain(inst, self.root, hooks, ctx);
        self.descend(inst, hooks, ctx);
    }

    /// Leave every active state (innermost first, recording history) and drop queued events.
    /// The next [`StateMachine::tick`] or [`StateMachine::start`] starts it again; history
    /// records survive.
    pub fn stop<H: StateHooks>(
        &self,
        inst: &mut MachineInstance,
        hooks: &mut H,
        ctx: &mut Context<'_>,
    ) {
        if !self.fits(inst) {
            *inst = self.instance();
        }
        inst.last_tick = ctx.tick;
        self.exit_to(inst, 0, hooks, ctx);
        inst.events.clear();
        inst.started = false;
    }

    /// Advance one tick and return how many transitions fired.
    ///
    /// Starts the machine first if needed. Handles queued events oldest first, running each to
    /// completion: the first enabled transition triggered by the event fires (searching from
    /// the leaf outward, declaration order within a state), then enabled eventless transitions
    /// fire until none is enabled, before the next event; an event nothing handles is dropped.
    /// Eventless transitions then settle once more (the only ones fired in a tick without
    /// events). Everything stops once the per-tick cap is reached; events not yet handled then
    /// stay queued for the next tick.
    /// Finally calls `update` on every active state, outermost first.
    pub fn tick<H: StateHooks>(
        &self,
        inst: &mut MachineInstance,
        hooks: &mut H,
        ctx: &mut Context<'_>,
    ) -> u32 {
        if !self.fits(inst) {
            *inst = self.instance();
        }
        if !inst.started {
            self.start(inst, hooks, ctx);
        }
        inst.last_tick = ctx.tick;
        let mut taken = 0u32;

        // Run to completion: after each event's transition the eventless transitions settle,
        // so the next event meets the state the last one led to.
        let mut handled = 0usize;
        while taken < self.max_transitions {
            let Some(&event) = inst.events.get(handled) else {
                break;
            };
            handled += 1;
            if let Some(t) = self.enabled(inst, Some(event), hooks, ctx) {
                self.fire(inst, t, hooks, ctx);
                taken += 1;
                self.settle(inst, &mut taken, hooks, ctx);
            }
        }
        let left = inst.events.len() - handled;
        inst.events.copy_within(handled.., 0);
        inst.events.truncate(left);
        self.settle(inst, &mut taken, hooks, ctx);

        for &state in &inst.active {
            hooks.update(state, ctx);
        }
        taken
    }

    /// A transition the game drives: from the active leaf to `to`, with the same exits and
    /// entries as a declared transition (so forcing the leaf itself re-enters it). Before the
    /// machine has started, enters `to` directly instead of the initial configuration.
    ///
    /// # Errors
    ///
    /// [`AiError::InvalidHandle`] when `to` is not a state of this machine or `inst` was made
    /// by another machine.
    pub fn force<H: StateHooks>(
        &self,
        inst: &mut MachineInstance,
        to: StateId,
        hooks: &mut H,
        ctx: &mut Context<'_>,
    ) -> Result<(), AiError> {
        if self.node(to.0).is_none() || !self.fits(inst) {
            return Err(AiError::InvalidHandle);
        }
        inst.last_tick = ctx.tick;
        match inst.leaf() {
            Some(leaf) if inst.started => {
                self.transfer(inst, leaf.0, to.0, None, hooks, ctx);
            }
            _ => {
                inst.started = true;
                self.enter_chain(inst, to.0, hooks, ctx);
                self.descend(inst, hooks, ctx);
            }
        }
        Ok(())
    }

    /// One [`DebugKind::State`] line per state in tree order: depth is the nesting depth, active
    /// marks the active configuration, and the value of an active state is the ticks it has been
    /// active as of the instance's latest call.
    pub fn inspect(&self, inst: &MachineInstance, out: &mut DebugSnapshot) {
        for &s in &self.order {
            let node = &self.nodes[usize::from(s)];
            let active = inst.active.get(usize::from(node.depth)) == Some(&StateId(s));
            let value = if active {
                let entered = inst.entered_at.get(usize::from(s)).copied().unwrap_or(0);
                let ticks = inst.last_tick.saturating_sub(entered);
                Fixed::from_int(i32::try_from(ticks).unwrap_or(i32::MAX))
            } else {
                Fixed::ZERO
            };
            out.push(
                node.depth,
                DebugKind::State,
                u64::from(s),
                active,
                None,
                value,
                &node.name,
            );
        }
    }

    fn node(&self, state: u16) -> Option<&Node> {
        self.nodes.get(usize::from(state))
    }

    fn parent_of(&self, state: u16) -> u16 {
        self.node(state).map_or(NONE, |n| n.parent)
    }

    /// Depth with "above the top level" as -1.
    fn level(&self, state: u16) -> i32 {
        self.node(state).map_or(-1, |n| i32::from(n.depth))
    }

    /// Whether `inst` was made by a machine of this shape.
    fn fits(&self, inst: &MachineInstance) -> bool {
        if inst.entered_at.len() != self.nodes.len() || inst.history.len() != self.nodes.len() {
            return false;
        }
        // A definition can change its hierarchy without changing its size.
        // Never keep a path that skips an ancestor in the new definition.
        let mut parent = NONE;
        for &StateId(state) in &inst.active {
            if self.parent_of(state) != parent {
                return false;
            }
            parent = state;
        }
        // A running path must still end at a leaf.
        !self.is_composite(StateId(parent))
    }

    /// How many active states a transition from `from` to `to` keeps: everything down to the
    /// deepest state that strictly contains both.
    fn kept(&self, from: u16, to: u16) -> usize {
        let mut a = self.parent_of(from);
        let mut b = self.parent_of(to);
        while self.level(a) > self.level(b) {
            a = self.parent_of(a);
        }
        while self.level(b) > self.level(a) {
            b = self.parent_of(b);
        }
        while a != b {
            a = self.parent_of(a);
            b = self.parent_of(b);
        }
        (self.level(a) + 1) as usize
    }

    /// The first enabled transition for `event` (or eventless when `None`), searching from the
    /// leaf outward and in declaration order within a state.
    fn enabled<H: StateHooks>(
        &self,
        inst: &MachineInstance,
        event: Option<EventId>,
        hooks: &mut H,
        ctx: &mut Context<'_>,
    ) -> Option<&Transition> {
        for &state in inst.active.iter().rev() {
            let node = &self.nodes[usize::from(state.0)];
            let entered = inst
                .entered_at
                .get(usize::from(state.0))
                .copied()
                .unwrap_or(0);
            let since = ctx.tick.saturating_sub(entered);
            // The builder partitions this immutable table by source state.
            let range = node.first_transition as usize..node.end_transition as usize;
            for t in &self.transitions[range] {
                if t.event != event || since < u64::from(t.after) {
                    continue;
                }
                if t.guard.is_none_or(|g| g.evaluate(hooks, ctx)) {
                    return Some(t);
                }
            }
        }
        None
    }

    /// Fire enabled eventless transitions until none is enabled or the per-tick cap is reached.
    fn settle<H: StateHooks>(
        &self,
        inst: &mut MachineInstance,
        taken: &mut u32,
        hooks: &mut H,
        ctx: &mut Context<'_>,
    ) {
        while *taken < self.max_transitions {
            let Some(t) = self.enabled(inst, None, hooks, ctx) else {
                break;
            };
            self.fire(inst, t, hooks, ctx);
            *taken += 1;
        }
    }

    fn fire<H: StateHooks>(
        &self,
        inst: &mut MachineInstance,
        t: &Transition,
        hooks: &mut H,
        ctx: &mut Context<'_>,
    ) {
        self.transfer(inst, t.from.0, t.to.0, t.action, hooks, ctx);
    }

    /// Leave, run the action, enter: the body of every transition.
    fn transfer<H: StateHooks>(
        &self,
        inst: &mut MachineInstance,
        from: u16,
        to: u16,
        action: Option<TaskId>,
        hooks: &mut H,
        ctx: &mut Context<'_>,
    ) {
        let keep = self.kept(from, to);
        self.exit_to(inst, keep, hooks, ctx);
        if let Some(action) = action {
            hooks.transition(action, ctx);
        }
        self.enter_chain(inst, to, hooks, ctx);
        self.descend(inst, hooks, ctx);
    }

    /// Leave active states until `keep` remain, innermost first, recording history first.
    fn exit_to<H: StateHooks>(
        &self,
        inst: &mut MachineInstance,
        keep: usize,
        hooks: &mut H,
        ctx: &mut Context<'_>,
    ) {
        let len = inst.active.len();
        if len <= keep {
            return;
        }
        let leaf = inst.active[len - 1].0;
        for i in keep..len - 1 {
            let state = inst.active[i].0;
            let record = match self.node(state).map(|n| n.history) {
                Some(History::Shallow) => inst.active[i + 1].0,
                Some(History::Deep) => leaf,
                _ => continue,
            };
            inst.history[usize::from(state)] = record;
        }
        for state in inst.active.drain(keep..).rev() {
            hooks.exit(state, ctx);
        }
    }

    /// Enter the ancestors of `target` that are not active yet, then `target`, outermost first.
    /// The active path must end at a strict ancestor of `target` (or be empty).
    fn enter_chain<H: StateHooks>(
        &self,
        inst: &mut MachineInstance,
        target: u16,
        hooks: &mut H,
        ctx: &mut Context<'_>,
    ) {
        // The builder validates initial children and transitions. force checks
        // its target and descend only restores history below the active leaf.
        let start = inst.active.len();
        let end = usize::from(self.nodes[usize::from(target)].depth) + 1;
        inst.active.resize(end, StateId(NONE));
        let mut cur = target;
        while let Some(n) = self.node(cur) {
            let depth = usize::from(n.depth);
            if depth < start {
                break;
            }
            inst.active[depth] = StateId(cur);
            cur = n.parent;
        }
        for depth in start..end {
            let state = inst.active[depth];
            inst.entered_at[usize::from(state.0)] = ctx.tick;
            hooks.enter(state, ctx);
        }
    }

    /// From the active leaf, keep entering by history record or initial child until the leaf
    /// is a leaf state.
    fn descend<H: StateHooks>(
        &self,
        inst: &mut MachineInstance,
        hooks: &mut H,
        ctx: &mut Context<'_>,
    ) {
        while let Some(&StateId(cur)) = inst.active.last() {
            let node = &self.nodes[usize::from(cur)];
            if node.initial == NONE {
                return;
            }
            let record = inst.history[usize::from(cur)];
            // A reloaded hierarchy may have moved the remembered state.
            let mut next = node.initial;
            if record != NONE && node.history != History::None {
                let mut ancestor = self.parent_of(record);
                while node.history == History::Deep && ancestor != NONE && ancestor != cur {
                    ancestor = self.parent_of(ancestor);
                }
                if ancestor == cur {
                    next = record;
                }
            }
            self.enter_chain(inst, next, hooks, ctx);
        }
    }
}

#[cfg(test)]
mod tests {
    use renew_rng::{Rng, Seed, StreamId};

    use super::*;
    use crate::{BlackboardSchema, Blackboards, BoardId, ConditionId, Conditions};

    /// Records every hook call as (kind, state or action).
    #[derive(Default)]
    struct Log {
        calls: Vec<(char, u16)>,
        flags: Vec<bool>,
    }

    impl Conditions for Log {
        fn condition(&mut self, c: ConditionId, _: &mut Context<'_>) -> bool {
            self.flags.get(c.0 as usize).copied().unwrap_or(false)
        }
    }

    impl StateHooks for Log {
        fn enter(&mut self, s: StateId, _: &mut Context<'_>) {
            self.calls.push(('+', s.0));
        }
        fn exit(&mut self, s: StateId, _: &mut Context<'_>) {
            self.calls.push(('-', s.0));
        }
        fn update(&mut self, s: StateId, _: &mut Context<'_>) {
            self.calls.push(('u', s.0));
        }
        fn transition(&mut self, a: TaskId, _: &mut Context<'_>) {
            self.calls.push(('t', a.0 as u16));
        }
    }

    impl Log {
        fn take(&mut self) -> Vec<(char, u16)> {
            core::mem::take(&mut self.calls)
        }
        fn changes(&mut self) -> Vec<(char, u16)> {
            self.take().into_iter().filter(|c| c.0 != 'u').collect()
        }
    }

    struct World {
        boards: Blackboards,
        agent: BoardId,
        rng: Rng,
    }

    impl World {
        fn new() -> Self {
            let mut boards = Blackboards::new(BlackboardSchema::new());
            let agent = boards.add_agent();
            World {
                boards,
                agent,
                rng: Rng::new(Seed::from_u64(1), StreamId::from_u64(0)),
            }
        }
        fn ctx(&mut self, tick: u64) -> Context<'_> {
            Context::new(&mut self.boards, self.agent, &mut self.rng, tick)
        }
    }

    fn ids(calls: &[(char, u16)]) -> String {
        use core::fmt::Write as _;
        calls.iter().fold(String::new(), |mut out, (k, s)| {
            let _ = write!(out, "{k}{s} ");
            out
        })
    }

    const GO: EventId = EventId(1);
    const BACK: EventId = EventId(2);

    #[test]
    fn exits_up_to_the_common_ancestor_then_enters_down() {
        let mut b = MachineBuilder::new();
        let root = b.state("root", None);
        let a = b.state("a", Some(root));
        let a1 = b.state("a1", Some(a));
        let a2 = b.state("a2", Some(a));
        let a2x = b.state("a2x", Some(a2));
        let bb = b.state("b", Some(root));
        let b1 = b.state("b1", Some(bb));
        b.transition(Transition::new(a1, b1).on(GO).with_action(TaskId(9)));
        b.transition(Transition::new(b1, a2).on(BACK));
        b.transition(Transition::new(a2x, a1).on(GO));
        let m = b.build().unwrap();
        let mut inst = m.instance();
        let mut world = World::new();
        let mut log = Log::default();

        m.start(&mut inst, &mut log, &mut world.ctx(0));
        assert_eq!(ids(&log.take()), "+0 +1 +2 ");
        assert_eq!(inst.active(), &[root, a, a1]);

        inst.post(GO);
        assert_eq!(m.tick(&mut inst, &mut log, &mut world.ctx(1)), 1);
        assert_eq!(ids(&log.take()), "-2 -1 t9 +5 +6 u0 u5 u6 ");

        inst.post(BACK);
        m.tick(&mut inst, &mut log, &mut world.ctx(2));
        // a2 is composite: it continues into its initial child.
        assert_eq!(ids(&log.changes()), "-6 -5 +1 +3 +4 ");
        assert_eq!(inst.leaf(), Some(a2x));

        inst.post(GO);
        m.tick(&mut inst, &mut log, &mut world.ctx(3));
        // The common ancestor is `a`: it stays active.
        assert_eq!(ids(&log.changes()), "-4 -3 +2 ");
        assert_eq!(inst.time_in(a, 3), Some(1));
        assert_eq!(inst.time_in(a1, 3), Some(0));
        assert_eq!(inst.time_in(bb, 3), None);
    }

    #[test]
    fn self_and_ancestor_transitions_are_external() {
        let mut b = MachineBuilder::new();
        let a = b.state("a", None);
        let a1 = b.state("a1", Some(a));
        let a2 = b.state("a2", Some(a));
        b.initial(a, a2);
        b.transition(Transition::new(a2, a2).on(GO));
        b.transition(Transition::new(a1, a).on(GO));
        b.transition(Transition::new(a2, a1).on(BACK));
        let m = b.build().unwrap();
        let mut inst = m.instance();
        let mut world = World::new();
        let mut log = Log::default();
        m.start(&mut inst, &mut log, &mut world.ctx(0));
        assert_eq!(ids(&log.take()), "+0 +2 ");

        inst.post(GO);
        m.tick(&mut inst, &mut log, &mut world.ctx(4));
        assert_eq!(ids(&log.changes()), "-2 +2 ");
        assert_eq!(
            inst.time_in(a2, 4),
            Some(0),
            "re-entering restarts the clock"
        );
        assert_eq!(inst.time_in(a, 4), Some(4));

        inst.post(BACK);
        inst.post(GO);
        m.tick(&mut inst, &mut log, &mut world.ctx(5));
        // a2 -> a1, then a1 -> a leaves and re-enters a, which starts at its initial child a2.
        assert_eq!(ids(&log.changes()), "-2 +1 -1 -0 +0 +2 ");

        // Forcing the leaf re-enters it; forcing an ancestor re-enters the ancestor.
        m.force(&mut inst, a2, &mut log, &mut world.ctx(6)).unwrap();
        assert_eq!(ids(&log.take()), "-2 +2 ");
        m.force(&mut inst, a, &mut log, &mut world.ctx(6)).unwrap();
        assert_eq!(ids(&log.take()), "-2 -0 +0 +2 ");
        assert_eq!(
            m.force(&mut inst, StateId(7), &mut log, &mut world.ctx(6)),
            Err(AiError::InvalidHandle)
        );
    }

    #[test]
    fn shallow_history_resumes_the_child_and_deep_history_the_leaf() {
        let mut b = MachineBuilder::new();
        let idle = b.state("idle", None);
        let shallow = b.state("shallow", None);
        let s1 = b.state("s1", Some(shallow));
        let s1a = b.state("s1a", Some(s1));
        let s1b = b.state("s1b", Some(s1));
        let _s2 = b.state("s2", Some(shallow));
        let deep = b.state("deep", None);
        let d1 = b.state("d1", Some(deep));
        let _d1a = b.state("d1a", Some(d1));
        let d1b = b.state("d1b", Some(d1));
        b.history(shallow, History::Shallow);
        b.history(deep, History::Deep);
        b.transition(Transition::new(shallow, idle).on(GO));
        b.transition(Transition::new(deep, idle).on(GO));
        let m = b.build().unwrap();
        let mut world = World::new();
        let mut log = Log::default();
        let mut inst = m.instance();

        // Without a record, a history state enters its initial child.
        m.start(&mut inst, &mut log, &mut world.ctx(0));
        m.force(&mut inst, shallow, &mut log, &mut world.ctx(0))
            .unwrap();
        assert_eq!(inst.active(), &[shallow, s1, s1a]);

        m.force(&mut inst, s1b, &mut log, &mut world.ctx(1))
            .unwrap();
        inst.post(GO);
        m.tick(&mut inst, &mut log, &mut world.ctx(2));
        assert_eq!(inst.active(), &[idle]);
        m.force(&mut inst, shallow, &mut log, &mut world.ctx(3))
            .unwrap();
        // Shallow: s1 again, but s1 has no history of its own, so its initial child.
        assert_eq!(inst.active(), &[shallow, s1, s1a]);

        m.force(&mut inst, d1b, &mut log, &mut world.ctx(4))
            .unwrap();
        inst.post(GO);
        m.tick(&mut inst, &mut log, &mut world.ctx(5));
        log.take();
        m.force(&mut inst, deep, &mut log, &mut world.ctx(6))
            .unwrap();
        assert_eq!(inst.active(), &[deep, d1, d1b]);
        assert_eq!(ids(&log.take()), "-0 +6 +7 +9 ");

        // Targeting a child explicitly ignores the parent's history.
        let before = inst.digest();
        inst.clear_history();
        assert_ne!(inst.digest(), before);
        m.force(&mut inst, idle, &mut log, &mut world.ctx(7))
            .unwrap();
        m.force(&mut inst, deep, &mut log, &mut world.ctx(8))
            .unwrap();
        assert_eq!(inst.leaf(), Some(d1b), "leaving recorded the leaf again");
        m.force(&mut inst, d1, &mut log, &mut world.ctx(9)).unwrap();
        assert_eq!(inst.active(), &[deep, d1, StateId(8)]);
    }

    #[test]
    fn inner_states_have_priority_then_declaration_order() {
        let mut b = MachineBuilder::new();
        let a = b.state("a", None);
        let a1 = b.state("a1", Some(a));
        let a2 = b.state("a2", Some(a));
        let a3 = b.state("a3", Some(a));
        let z = b.state("z", None);
        b.transition(Transition::new(a, z).on(GO));
        b.transition(
            Transition::new(a1, a3)
                .on(GO)
                .when(Condition::Game(ConditionId(0))),
        );
        b.transition(Transition::new(a1, a2).on(GO));
        let m = b.build().unwrap();
        let mut world = World::new();
        let mut log = Log {
            flags: vec![false],
            ..Log::default()
        };
        let mut inst = m.instance();

        inst.post(GO);
        assert_eq!(m.tick(&mut inst, &mut log, &mut world.ctx(0)), 1);
        assert_eq!(
            inst.leaf(),
            Some(a2),
            "the guarded inner transition is skipped"
        );

        m.force(&mut inst, a1, &mut log, &mut world.ctx(1)).unwrap();
        log.flags[0] = true;
        inst.post(GO);
        m.tick(&mut inst, &mut log, &mut world.ctx(1));
        assert_eq!(inst.leaf(), Some(a3), "declaration order within a state");

        // a3 has no transition on GO: the outer state handles it.
        inst.post(GO);
        m.tick(&mut inst, &mut log, &mut world.ctx(2));
        assert_eq!(inst.leaf(), Some(z));

        // Nothing handles GO in z: the event is dropped.
        inst.post(GO);
        assert_eq!(m.tick(&mut inst, &mut log, &mut world.ctx(3)), 0);
        assert_eq!(inst.pending(), []);
    }

    #[test]
    fn guards_and_waits_gate_eventless_transitions() {
        let mut b = MachineBuilder::new();
        let a = b.state("a", None);
        let z = b.state("z", None);
        b.transition(
            Transition::new(a, z)
                .after(3)
                .when(Condition::Game(ConditionId(0))),
        );
        let m = b.build().unwrap();
        let mut world = World::new();
        let mut log = Log {
            flags: vec![true],
            ..Log::default()
        };
        let mut inst = m.instance();
        // The first tick starts the machine at tick 10.
        for t in 10..13 {
            assert_eq!(
                m.tick(&mut inst, &mut log, &mut world.ctx(t)),
                0,
                "tick {t}"
            );
        }
        log.flags[0] = false;
        assert_eq!(m.tick(&mut inst, &mut log, &mut world.ctx(13)), 0);
        assert_eq!(m.tick(&mut inst, &mut log, &mut world.ctx(14)), 0);
        log.flags[0] = true;
        assert_eq!(m.tick(&mut inst, &mut log, &mut world.ctx(15)), 1);
        assert_eq!(inst.leaf(), Some(z));
    }

    #[test]
    fn the_per_tick_cap_stops_a_cycle() {
        let mut b = MachineBuilder::new();
        let a = b.state("a", None);
        let z = b.state("z", None);
        b.transition(Transition::new(a, z));
        b.transition(Transition::new(z, a));
        let m = b.build().unwrap();
        let mut world = World::new();
        let mut log = Log::default();
        let mut inst = m.instance();
        assert_eq!(m.tick(&mut inst, &mut log, &mut world.ctx(0)), 8);
        assert_eq!(inst.leaf(), Some(a));

        b.max_transitions_per_tick(3);
        let m = b.build().unwrap();
        let mut inst = m.instance();
        assert_eq!(m.tick(&mut inst, &mut log, &mut world.ctx(0)), 3);
        assert_eq!(inst.leaf(), Some(z));

        // Events count towards the cap; the ones not reached wait for the next tick.
        let mut b = MachineBuilder::new();
        let a = b.state("a", None);
        let z = b.state("z", None);
        b.transition(Transition::new(a, z).on(GO));
        b.transition(Transition::new(z, a).on(GO));
        b.max_transitions_per_tick(3);
        let m = b.build().unwrap();
        let mut inst = m.instance();
        for _ in 0..4 {
            inst.post(GO);
        }
        assert_eq!(m.tick(&mut inst, &mut log, &mut world.ctx(0)), 3);
        assert_eq!(inst.leaf(), Some(z));
        assert_eq!(inst.pending(), &[GO]);
        assert_eq!(m.tick(&mut inst, &mut log, &mut world.ctx(1)), 1);
        assert_eq!(inst.leaf(), Some(a));
    }

    #[test]
    fn build_rejects_malformed_machines() {
        assert_eq!(
            MachineBuilder::new().build().unwrap_err(),
            AiError::InvalidMachine
        );
        let mut b = MachineBuilder::new();
        let a = b.state("a", None);
        let _a1 = b.state("a1", Some(a));
        let z = b.state("z", None);
        b.initial(a, z);
        assert_eq!(b.build().unwrap_err(), AiError::InvalidMachine);

        let mut b = MachineBuilder::new();
        let a = b.state("a", None);
        b.transition(Transition::new(a, StateId(5)));
        assert_eq!(b.build().unwrap_err(), AiError::InvalidMachine);

        let mut b = MachineBuilder::new();
        b.state("a", Some(StateId(3)));
        assert_eq!(b.build().unwrap_err(), AiError::InvalidMachine);

        let mut b = MachineBuilder::new();
        let a = b.state("a", None);
        let a1x = b.state("a1", Some(a));
        b.history(a1x, History::Deep);
        assert_eq!(b.build().unwrap_err(), AiError::InvalidMachine);

        let mut b = MachineBuilder::new();
        let a = b.state("a", None);
        let a1y = b.state("a1", Some(a));
        b.initial_root(a1y);
        assert_eq!(b.build().unwrap_err(), AiError::InvalidMachine);

        let mut b = MachineBuilder::new();
        b.state("a", None);
        b.max_transitions_per_tick(0);
        assert_eq!(b.build().unwrap_err(), AiError::InvalidParameter);

        let mut b = MachineBuilder::new();
        let a = b.state("a", None);
        b.state("b", Some(a));
        let m = b.build().unwrap();
        assert_eq!(m.state_count(), 2);
        assert_eq!(m.name(StateId(1)), "b");
        assert_eq!(m.parent(StateId(1)), Some(a));
        assert_eq!(m.find("b"), Some(StateId(1)));
        assert!(m.is_composite(a));
    }

    #[test]
    fn same_inputs_give_the_same_digest_and_inspect_shows_the_path() {
        let build = || {
            let mut b = MachineBuilder::new();
            let a = b.state("a", None);
            let a1 = b.state("a1", Some(a));
            let a2 = b.state("a2", Some(a));
            b.history(a, History::Deep);
            b.transition(Transition::new(a1, a2).on(GO));
            b.transition(Transition::new(a2, a1).after(2));
            b.build().unwrap()
        };
        let run = |events: &[u64]| {
            let m = build();
            let mut world = World::new();
            let mut log = Log::default();
            let mut inst = m.instance();
            for t in 0..10 {
                if events.contains(&t) {
                    inst.post(GO);
                }
                m.tick(&mut inst, &mut log, &mut world.ctx(t));
            }
            let mut snap = DebugSnapshot::new();
            m.inspect(&inst, &mut snap);
            (inst.digest(), snap.to_string())
        };
        let (d1, text) = run(&[2, 8]);
        assert_eq!(run(&[2, 8]).0, d1);
        assert_ne!(run(&[2, 7]).0, d1);
        assert_eq!(
            text,
            "* state 0 a = 9.000\n    state 1 a1\n  * state 2 a2 = 1.000\n"
        );
    }

    /// Review m2: eventless transitions settle after each event (run to completion), so a
    /// second event queued in the same tick sees the state the first one led to.
    #[test]
    #[allow(clippy::many_single_char_names)]
    fn eventless_transitions_settle_between_events() {
        const E1: EventId = EventId(7);
        const E2: EventId = EventId(8);
        let mut b = MachineBuilder::new();
        let a = b.state("a", None);
        let bb = b.state("b", None);
        let c = b.state("c", None);
        let d = b.state("d", None);
        b.transition(Transition::new(a, bb).on(E1));
        b.transition(Transition::new(bb, c));
        b.transition(Transition::new(c, d).on(E2));
        let m = b.build().unwrap();
        let mut world = World::new();
        let mut log = Log::default();
        let mut inst = m.instance();
        m.start(&mut inst, &mut log, &mut world.ctx(0));
        inst.post(E1);
        inst.post(E2);
        assert_eq!(m.tick(&mut inst, &mut log, &mut world.ctx(1)), 3);
        assert_eq!(inst.leaf(), Some(d));
        assert_eq!(inst.pending(), &[] as &[EventId]);
    }

    #[test]
    fn forcing_starting_and_stopping_keep_the_chain_and_queue_coherent() {
        let mut b = MachineBuilder::default();
        let root = b.state("root", None);
        let leaf = b.state("child", Some(root));
        let m = b.event_capacity(2).build().unwrap();
        assert_eq!(m.transition_count(), 0);
        assert_eq!(m.depth(root), Some(0));
        assert_eq!(m.depth(leaf), Some(1));
        let mut w = World::new();
        let mut log = Log::default();
        let mut inst = m.instance();
        assert!(!inst.is_started());
        m.force(&mut inst, leaf, &mut log, &mut w.ctx(0)).unwrap();
        assert!(inst.is_started());
        assert_eq!(inst.active(), &[root, leaf]);
        let before = inst.digest();
        inst.post(GO);
        assert_ne!(before, inst.digest());
        inst.clear_events();
        assert_eq!(before, inst.digest());
        m.start(&mut inst, &mut log, &mut w.ctx(1));
        assert_eq!(ids(&log.take()), "+0 +1 -1 -0 +0 +1 ");
        m.stop(&mut inst, &mut log, &mut w.ctx(2));
        assert!(!inst.is_started());
        assert_eq!(inst.active(), []);
        let mut small = MachineBuilder::new();
        small.state("one", None);
        let other = small.build().unwrap();
        other.start(&mut inst, &mut log, &mut w.ctx(3));
        assert_eq!(inst.active(), &[root]);
        m.stop(&mut inst, &mut log, &mut w.ctx(4));
        assert_eq!(inst.active(), []);
        other.tick(&mut inst, &mut log, &mut w.ctx(5));
        assert_eq!(inst.active(), &[root]);
    }
    #[test]
    fn builder_rejects_bad_history_and_exhausted_ids() {
        let mut b = MachineBuilder::default();
        b.state("root", None);
        b.history(StateId(1), History::Deep);
        assert_eq!(b.build().unwrap_err(), AiError::InvalidMachine);
        let mut b = MachineBuilder::default();
        for _ in 0..NONE {
            b.state("", None);
        }
        assert_eq!(b.state("over", None), StateId(NONE));
        assert_eq!(b.state("still over", None), StateId(NONE));
        assert_eq!(b.build().unwrap_err(), AiError::TooLarge);
    }

    #[test]
    fn stopping_twice_and_forcing_a_parent_only_exit_live_states() {
        let mut b = MachineBuilder::new();
        let root = b.state("root", None);
        let child = b.state("child", Some(root));
        let m = b.build().unwrap();
        let mut inst = m.instance();
        let mut w = World::new();
        let mut log = Log::default();
        m.start(&mut inst, &mut log, &mut w.ctx(0));
        m.force(&mut inst, root, &mut log, &mut w.ctx(1)).unwrap();
        assert_eq!(inst.active(), &[root, child]);
        assert_eq!(ids(&log.take()), "+0 +1 -1 -0 +0 +1 ");
        m.stop(&mut inst, &mut log, &mut w.ctx(2));
        m.stop(&mut inst, &mut log, &mut w.ctx(3));
        assert_eq!(ids(&log.take()), "-1 -0 ");
    }

    #[test]
    fn history_for_an_unrelated_state_cannot_redirect_a_new_hierarchy() {
        let mut b = MachineBuilder::new();
        let root = b.state("root", None);
        b.state("old", Some(root));
        b.state("outside", None);
        b.history(root, History::Deep);
        let old = b.build().unwrap();
        let mut inst = old.instance();
        let mut world = World::new();
        let mut log = Log::default();
        old.start(&mut inst, &mut log, &mut world.ctx(1));
        let mut running = inst.clone();
        old.stop(&mut inst, &mut log, &mut world.ctx(2));

        let mut b = MachineBuilder::new();
        let root = b.state("root", None);
        b.state("outside", None);
        let child = b.state("new", Some(root));
        b.history(root, History::Deep);
        let new = b.build().unwrap();
        new.start(&mut inst, &mut log, &mut world.ctx(3));
        assert_eq!(inst.active(), &[root, child]);
        new.tick(&mut running, &mut log, &mut world.ctx(4));
        assert_eq!(running.active(), &[root, child]);

        // Keeping both ancestors but giving the old leaf a child also
        // invalidates the path, even though its entire prefix still fits.
        let mut b = MachineBuilder::new();
        let root = b.state("root", None);
        let branch = b.state("old", Some(root));
        let leaf = b.state("new", Some(branch));
        let expanded = b.build().unwrap();
        old.start(&mut running, &mut log, &mut world.ctx(5));
        assert_eq!(running.active(), &[root, branch]);
        expanded.tick(&mut running, &mut log, &mut world.ctx(6));
        assert_eq!(running.active(), &[root, branch, leaf]);
    }
}
