//! Goal-oriented action planning: boolean world facts, actions with preconditions, effects and
//! costs, an A* planner that finds the cheapest action sequence reaching a goal, and a per-agent
//! runner that picks goals, plans, runs the steps through the game's tasks and replans when the
//! world stops matching the plan.
//!
//! # Search
//!
//! The planner searches forward from the current world state. Each expansion tries the actions
//! in index order; an action applies when it is usable and its precondition holds, and one that
//! changes nothing is skipped. The heuristic is the number of unsatisfied goal facts divided by
//! the most goal facts one usable action can set to the goal's value, rounded up, times the
//! cheapest such action's cost. It never overestimates and never drops by more than an
//! action's cost along an edge, so with a closed set the first plan found is the cheapest.
//!
//! **Ties.** Open nodes are expanded in order of `(f, h, discovery order)`: lowest estimated
//! total first, then the one closer to the goal, then the one found first. A node's path only
//! changes for a strictly cheaper one. Among plans of equal cost the planner therefore returns
//! the one this order reaches first, which is the same plan for the same inputs on every run.

use renew_fixed::{Digest, Fixed};

use crate::{
    AiError, Condition, Conditions, Context, DebugKind, DebugSnapshot, Status, TASK_MEMORY,
    TaskCall, TaskId, Tasks,
};

/// The most facts a planning domain can declare: one bit each of a [`WorldState`].
pub const MAX_FACTS: usize = 64;

/// The dearest an action can be: costs above it (declared or from [`PlannerHooks::cost`]) are
/// clamped to it, so plan costs add up without saturating and the cheapest plan stays
/// distinguishable from a dearer one. A cost this high reads as "only if nothing else works".
pub const MAX_ACTION_COST: Fixed = Fixed::from_int(1 << 20);

const NO_ACTION: u16 = u16::MAX;
const NO_GOAL: u16 = u16::MAX;
const NO_NODE: u32 = u32::MAX;
/// Search nodes one search may hold before it reports running out of budget.
const MAX_NODES: usize = (u32::MAX / 2) as usize;
/// Plan steps a runner reserves room for when it is made.
const PLAN_CAPACITY: usize = 16;

/// One boolean fact of a planning domain: its bit index in a [`WorldState`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Fact(pub u8);

impl Fact {
    /// The fact's bit in a [`WorldState`] (zero for an index past 63, which no domain declares).
    #[must_use]
    pub const fn bit(self) -> u64 {
        if (self.0 as usize) < MAX_FACTS {
            1 << self.0
        } else {
            0
        }
    }
}

/// Every fact's value at once: bit `i` holds fact `i`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WorldState(pub u64);

impl WorldState {
    /// Whether `fact` holds.
    #[must_use]
    pub const fn get(self, fact: Fact) -> bool {
        self.0 & fact.bit() != 0
    }

    /// A copy with `fact` set to `value`.
    #[must_use]
    pub const fn with(self, fact: Fact, value: bool) -> Self {
        let bit = fact.bit();
        WorldState(if value { self.0 | bit } else { self.0 & !bit })
    }

    /// Set `fact` to `value`.
    pub fn set(&mut self, fact: Fact, value: bool) {
        *self = self.with(fact, value);
    }
}

/// Values for some of the facts: a precondition, an effect or a goal. Facts outside `mask` are
/// not cared about (conditions) or left alone (effects).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FactSet {
    /// Bit `i` set: the set says something about fact `i`.
    pub mask: u64,
    /// The value of each fact in `mask`. Bits outside `mask` must be zero.
    pub values: u64,
}

impl FactSet {
    /// A set saying nothing about any fact (always satisfied, changes nothing).
    #[must_use]
    pub const fn new() -> Self {
        FactSet { mask: 0, values: 0 }
    }

    /// A copy that also says `fact` is `value`.
    #[must_use]
    pub const fn with(self, fact: Fact, value: bool) -> Self {
        let bit = fact.bit();
        FactSet {
            mask: self.mask | bit,
            values: if value {
                self.values | bit
            } else {
                self.values & !bit
            },
        }
    }

    /// The value the set gives `fact`, if it mentions it.
    #[must_use]
    pub const fn get(self, fact: Fact) -> Option<bool> {
        let bit = fact.bit();
        if self.mask & bit == 0 {
            None
        } else {
            Some(self.values & bit != 0)
        }
    }

    /// Whether `world` has every value the set requires.
    #[must_use]
    pub const fn satisfied_by(self, world: WorldState) -> bool {
        (world.0 ^ self.values) & self.mask == 0
    }

    /// `world` with the set's values written over it (applying an effect).
    #[must_use]
    pub const fn apply(self, world: WorldState) -> WorldState {
        WorldState((world.0 & !self.mask) | (self.values & self.mask))
    }

    /// How many of the set's facts `world` gets wrong.
    #[must_use]
    pub const fn unsatisfied(self, world: WorldState) -> u32 {
        ((world.0 ^ self.values) & self.mask).count_ones()
    }

    /// How many facts the set mentions.
    #[must_use]
    pub const fn len(self) -> u32 {
        self.mask.count_ones()
    }

    /// True when the set mentions no fact.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.mask == 0
    }
}

/// Something an agent can do: what it needs, what it changes, what it costs and which game task
/// carries it out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoapAction {
    /// A name for debug output.
    pub name: String,
    /// Facts that must hold before the action can start.
    pub pre: FactSet,
    /// Facts the action sets when it succeeds.
    pub effects: FactSet,
    /// The base cost, at least zero; [`PlannerHooks::cost`] may change it per plan.
    pub cost: Fixed,
    /// The game task that performs the action.
    pub task: TaskId,
    /// A procedural precondition checked against the real world when planning starts and while
    /// the action runs; the planner itself never reasons about it.
    pub context: Option<Condition>,
}

impl GoapAction {
    /// An action named `name` that runs `task` for `cost`, needing and changing nothing yet.
    #[must_use]
    pub fn new(name: &str, task: TaskId, cost: Fixed) -> Self {
        GoapAction {
            name: name.to_owned(),
            pre: FactSet::new(),
            effects: FactSet::new(),
            cost,
            task,
            context: None,
        }
    }

    /// The same action, also requiring `fact` to be `value`.
    #[must_use]
    pub fn requires(mut self, fact: Fact, value: bool) -> Self {
        self.pre = self.pre.with(fact, value);
        self
    }

    /// The same action, also setting `fact` to `value`.
    #[must_use]
    pub fn causes(mut self, fact: Fact, value: bool) -> Self {
        self.effects = self.effects.with(fact, value);
        self
    }

    /// The same action, usable only while `condition` holds.
    #[must_use]
    pub fn when(mut self, condition: Condition) -> Self {
        self.context = Some(condition);
        self
    }
}

/// A state of the world an agent wants, and how much it wants it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Goal {
    /// A name for debug output.
    pub name: String,
    /// The facts that must hold for the goal to be met.
    pub condition: FactSet,
    /// The base priority; [`PlannerHooks::priority`] may change it when goals are selected.
    pub priority: Fixed,
}

impl Goal {
    /// A goal named `name`, met when `condition` holds, with base `priority`.
    #[must_use]
    pub fn new(name: &str, condition: FactSet, priority: Fixed) -> Self {
        Goal {
            name: name.to_owned(),
            condition,
            priority,
        }
    }
}

/// Builds a [`Domain`]: declare the facts, then the actions and goals that use them.
#[derive(Clone, Debug, Default)]
pub struct DomainBuilder {
    facts: Vec<String>,
    actions: Vec<GoapAction>,
    goals: Vec<Goal>,
}

impl DomainBuilder {
    /// An empty builder.
    #[must_use]
    pub fn new() -> Self {
        DomainBuilder::default()
    }

    /// Declare a fact, or return the fact already declared with `name`.
    ///
    /// # Errors
    ///
    /// [`AiError::TooManyFacts`] when [`MAX_FACTS`] facts are already declared.
    pub fn fact(&mut self, name: &str) -> Result<Fact, AiError> {
        if let Some(i) = self.facts.iter().position(|f| f == name) {
            return Ok(Fact(i as u8));
        }
        if self.facts.len() >= MAX_FACTS {
            return Err(AiError::TooManyFacts);
        }
        self.facts.push(name.to_owned());
        Ok(Fact((self.facts.len() - 1) as u8))
    }

    /// Add an action and return its index. Lower indices are tried first.
    ///
    /// # Errors
    ///
    /// [`AiError::TooLarge`] when 65535 actions are already declared.
    pub fn action(&mut self, action: GoapAction) -> Result<u16, AiError> {
        if self.actions.len() >= usize::from(NO_ACTION) {
            return Err(AiError::TooLarge);
        }
        self.actions.push(action);
        Ok((self.actions.len() - 1) as u16)
    }

    /// Add a goal and return its index. Lower indices win priority ties.
    ///
    /// # Errors
    ///
    /// [`AiError::TooLarge`] when 65535 goals are already declared.
    pub fn goal(&mut self, goal: Goal) -> Result<u16, AiError> {
        if self.goals.len() >= usize::from(NO_GOAL) {
            return Err(AiError::TooLarge);
        }
        self.goals.push(goal);
        Ok((self.goals.len() - 1) as u16)
    }

    /// Check the declarations and build the domain.
    ///
    /// # Errors
    ///
    /// - [`AiError::InvalidHandle`] when a precondition, effect or goal mentions a fact that was
    ///   never declared.
    /// - [`AiError::InvalidParameter`] when an action costs less than zero, or a fact set has
    ///   value bits outside its mask.
    pub fn build(&self) -> Result<Domain, AiError> {
        let declared = if self.facts.len() >= MAX_FACTS {
            u64::MAX
        } else {
            (1u64 << self.facts.len()) - 1
        };
        let check = |set: FactSet| {
            if set.mask & !declared != 0 {
                Err(AiError::InvalidHandle)
            } else if set.values & !set.mask != 0 {
                Err(AiError::InvalidParameter)
            } else {
                Ok(())
            }
        };
        for action in &self.actions {
            check(action.pre)?;
            check(action.effects)?;
            if action.cost < Fixed::ZERO {
                return Err(AiError::InvalidParameter);
            }
        }
        for goal in &self.goals {
            check(goal.condition)?;
        }
        Ok(Domain {
            facts: self.facts.clone(),
            actions: self.actions.clone(),
            goals: self.goals.clone(),
        })
    }
}

/// A planning domain: facts, actions and goals, shared by every agent that plans in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Domain {
    facts: Vec<String>,
    actions: Vec<GoapAction>,
    goals: Vec<Goal>,
}

impl Domain {
    /// The number of declared facts.
    #[must_use]
    pub fn fact_count(&self) -> usize {
        self.facts.len()
    }

    /// The name `fact` was declared with (empty for an undeclared fact).
    #[must_use]
    pub fn fact_name(&self, fact: Fact) -> &str {
        self.facts
            .get(usize::from(fact.0))
            .map_or("", String::as_str)
    }

    /// The fact declared with `name`.
    #[must_use]
    pub fn find_fact(&self, name: &str) -> Option<Fact> {
        self.facts
            .iter()
            .position(|f| f == name)
            .map(|i| Fact(i as u8))
    }

    /// The actions, by index.
    #[must_use]
    pub fn actions(&self) -> &[GoapAction] {
        &self.actions
    }

    /// The action at `index`.
    #[must_use]
    pub fn action(&self, index: u16) -> Option<&GoapAction> {
        self.actions.get(usize::from(index))
    }

    /// The goals, by index.
    #[must_use]
    pub fn goals(&self) -> &[Goal] {
        &self.goals
    }

    /// The goal at `index`.
    #[must_use]
    pub fn goal(&self, index: u16) -> Option<&Goal> {
        self.goals.get(usize::from(index))
    }
}

/// The game's say in planning: dynamic action costs and goal priorities. Both default to the
/// values declared in the domain.
pub trait PlannerHooks: Conditions {
    /// The cost of `action` for this plan, given its declared `base` cost. Asked once per usable
    /// action each time the runner plans; a result below zero counts as zero and one above
    /// [`MAX_ACTION_COST`] as that.
    fn cost(&mut self, action: u16, base: Fixed, ctx: &mut Context<'_>) -> Fixed {
        let _ = (action, ctx);
        base
    }

    /// The priority of `goal` now, given its declared `base` priority. Asked whenever the
    /// runner selects goals, for every goal not yet met.
    fn priority(&mut self, goal: u16, base: Fixed, ctx: &mut Context<'_>) -> Fixed {
        let _ = (goal, ctx);
        base
    }
}

/// Where a search stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PlanStatus {
    /// No search has begun.
    #[default]
    Idle,
    /// A search has begun and needs more [`Planner::advance`] calls.
    Searching,
    /// A plan was found (possibly empty, when the start already meets the goal).
    Found,
    /// Every reachable state was explored without meeting the goal.
    NoPlan,
    /// The expansion budget ran out before a plan was found.
    OutOfBudget,
}

impl PlanStatus {
    /// A stable small number for digests and debug output.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            PlanStatus::Idle => 0,
            PlanStatus::Searching => 1,
            PlanStatus::Found => 2,
            PlanStatus::NoPlan => 3,
            PlanStatus::OutOfBudget => 4,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SearchNode {
    state: WorldState,
    g: Fixed,
    h: Fixed,
    parent: u32,
    action: u16,
    closed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OpenEntry {
    f: Fixed,
    h: Fixed,
    seq: u64,
    node: u32,
    /// The node's cost when the entry was pushed; a cheaper path since makes the entry stale.
    g: Fixed,
}

impl OpenEntry {
    fn before(&self, other: &OpenEntry) -> bool {
        (self.f, self.h, self.seq) < (other.f, other.h, other.seq)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Slot {
    key: u64,
    node: u32,
    /// Live only when equal to the planner's current stamp.
    stamp: u32,
}

/// A fixed, well-mixed hash of a world state (the splitmix64 finaliser).
fn mix(key: u64) -> u64 {
    let mut z = key.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// The node holding `key`, in an open-addressing table that is never more than half full.
fn find_slot(table: &[Slot], stamp: u32, key: u64) -> Option<u32> {
    if table.is_empty() {
        return None;
    }
    let mask = table.len() - 1;
    let mut i = mix(key) as usize & mask;
    loop {
        let slot = table.get(i)?;
        if slot.stamp != stamp {
            return None;
        }
        if slot.key == key {
            return Some(slot.node);
        }
        i = (i + 1) & mask;
    }
}

fn insert_slot(table: &mut [Slot], stamp: u32, key: u64, node: u32) {
    if table.is_empty() {
        return;
    }
    let mask = table.len() - 1;
    let mut i = mix(key) as usize & mask;
    while let Some(slot) = table.get_mut(i) {
        if slot.stamp != stamp {
            *slot = Slot { key, node, stamp };
            return;
        }
        i = (i + 1) & mask;
    }
}

/// Reusable A* scratch, shared by every agent that plans: one search at a time, either all at
/// once ([`Planner::plan`]) or spread over ticks ([`Planner::begin`], [`Planner::advance`]).
///
/// Actions that change no fact relevant to the goal (the goal's facts and, recursively, the
/// preconditions of actions that change relevant facts) are left out of each search: dropping
/// them from a plan never breaks it or makes it dearer, and left in they would multiply the
/// states searched. Zero-cost actions that do matter still widen the search; give actions a
/// small positive cost where possible.
///
/// Its storage grows to the largest search it has run and is reused after that.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Planner {
    nodes: Vec<SearchNode>,
    open: Vec<OpenEntry>,
    table: Vec<Slot>,
    stamp: u32,
    seq: u64,
    usable: Vec<bool>,
    costs: Vec<Fixed>,
    goal: FactSet,
    start: WorldState,
    /// The most goal facts one usable action sets to the goal's value.
    reach: u32,
    /// The cheapest usable action that sets a goal fact to the goal's value.
    min_cost: Fixed,
    status: PlanStatus,
    expanded: u32,
    max_expansions: u32,
    found: u32,
}

impl Default for Planner {
    fn default() -> Self {
        Self::new()
    }
}

impl Planner {
    /// An empty planner; storage grows with the first searches.
    #[must_use]
    pub fn new() -> Self {
        Self::with_capacity(0)
    }

    /// A planner with room for searches of `nodes` states before it needs to grow.
    #[must_use]
    pub fn with_capacity(nodes: usize) -> Self {
        let slots = if nodes == 0 {
            0
        } else {
            (nodes * 2).next_power_of_two()
        };
        Planner {
            nodes: Vec::with_capacity(nodes),
            open: Vec::with_capacity(nodes),
            table: vec![Slot::default(); slots],
            stamp: 0,
            seq: 0,
            usable: Vec::new(),
            costs: Vec::new(),
            goal: FactSet::new(),
            start: WorldState(0),
            reach: 0,
            min_cost: Fixed::ZERO,
            status: PlanStatus::Idle,
            expanded: 0,
            max_expansions: 0,
            found: NO_NODE,
        }
    }

    /// Plan from `start` to `goal` in one call, expanding at most `max_expansions` states, and
    /// write the action indices to `out` (cleared first). Returns the status and the plan's cost
    /// (zero unless a plan was found).
    ///
    /// `usable[i]` false leaves action `i` out; `costs[i]` replaces its base cost (clamped to
    /// zero up to [`MAX_ACTION_COST`]). Actions past the end of either slice are usable at their base cost, so
    /// empty slices plan with the domain as declared.
    #[allow(clippy::too_many_arguments)]
    pub fn plan(
        &mut self,
        domain: &Domain,
        start: WorldState,
        goal: FactSet,
        usable: &[bool],
        costs: &[Fixed],
        max_expansions: u32,
        out: &mut Vec<u16>,
    ) -> (PlanStatus, Fixed) {
        self.begin(domain, start, goal, usable, costs, max_expansions);
        let status = self.advance(domain, u32::MAX);
        let cost = self.take_plan(out).unwrap_or(Fixed::ZERO);
        (status, cost)
    }

    /// Start a search (see [`Planner::plan`] for the arguments); [`Planner::advance`] does the
    /// work. Any search in progress is dropped.
    pub fn begin(
        &mut self,
        domain: &Domain,
        start: WorldState,
        goal: FactSet,
        usable: &[bool],
        costs: &[Fixed],
        max_expansions: u32,
    ) {
        self.nodes.clear();
        self.open.clear();
        self.seq = 0;
        self.expanded = 0;
        self.found = NO_NODE;
        self.max_expansions = max_expansions;
        self.goal = goal;
        self.start = start;
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            for slot in &mut self.table {
                slot.stamp = 0;
            }
            self.stamp = 1;
        }
        self.usable.clear();
        self.costs.clear();
        for (i, action) in domain.actions.iter().enumerate() {
            self.usable.push(usable.get(i).copied().unwrap_or(true));
            self.costs.push(
                costs
                    .get(i)
                    .copied()
                    .unwrap_or(action.cost)
                    .clamp(Fixed::ZERO, MAX_ACTION_COST),
            );
        }
        // Relevance: the facts the goal names, and the preconditions of every action that
        // changes a relevant fact, to a fixed point. An action that changes no relevant fact
        // can be dropped from any plan without breaking it or making it dearer, so it is left
        // out of the search, where it would only multiply the states (zero-cost ones most).
        let mut relevant = goal.mask;
        loop {
            let mut grown = relevant;
            for (i, action) in domain.actions.iter().enumerate() {
                if self.usable[i] && action.effects.mask & relevant != 0 {
                    grown |= action.pre.mask;
                }
            }
            if grown == relevant {
                break;
            }
            relevant = grown;
        }
        let mut reach = 0;
        let mut min_cost = Fixed::MAX;
        for (i, action) in domain.actions.iter().enumerate() {
            if action.effects.mask & relevant == 0 {
                self.usable[i] = false;
            }
            let effects = action.effects;
            let helps = (effects.mask & goal.mask & !(effects.values ^ goal.values)).count_ones();
            if self.usable[i] && helps > 0 {
                reach = reach.max(helps);
                min_cost = min_cost.min(self.costs[i]);
            }
        }
        self.reach = reach;
        self.min_cost = if reach == 0 { Fixed::ZERO } else { min_cost };
        self.status = PlanStatus::Searching;
        let h = self.heuristic(start);
        self.add_node(start, Fixed::ZERO, h, NO_NODE, NO_ACTION);
    }

    /// Continue the search for at most `budget` expansions and return where it stands. Once the
    /// search has finished this returns its final status without doing anything.
    /// Pass the same domain as to [`Self::begin`]. If its action count changes during
    /// the search, the planner stops with [`PlanStatus::NoPlan`].
    pub fn advance(&mut self, domain: &Domain, budget: u32) -> PlanStatus {
        if self.status != PlanStatus::Searching {
            return self.status;
        }
        if domain.actions.len() != self.costs.len() {
            self.status = PlanStatus::NoPlan;
            return self.status;
        }
        let mut done = 0u32;
        loop {
            let Some(top) = self.open.first().copied() else {
                self.status = PlanStatus::NoPlan;
                break;
            };
            let node = self.nodes[top.node as usize];
            if node.closed || node.g != top.g {
                self.pop_open();
                continue;
            }
            if self.goal.satisfied_by(node.state) {
                self.pop_open();
                self.found = top.node;
                self.status = PlanStatus::Found;
                break;
            }
            if self.expanded >= self.max_expansions || self.nodes.len() >= MAX_NODES {
                self.status = PlanStatus::OutOfBudget;
                break;
            }
            if done >= budget {
                break;
            }
            self.pop_open();
            done += 1;
            self.expanded += 1;
            self.expand(domain, top.node, node);
        }
        self.status
    }

    /// Write the plan found by the last search to `out` (cleared first) and return its cost, or
    /// `None` when the last search has not found one.
    pub fn take_plan(&self, out: &mut Vec<u16>) -> Option<Fixed> {
        out.clear();
        if self.status != PlanStatus::Found {
            return None;
        }
        let cost = self.nodes.get(self.found as usize)?.g;
        let mut at = self.found;
        while let Some(node) = self.nodes.get(at as usize) {
            if node.action == NO_ACTION {
                break;
            }
            out.push(node.action);
            at = node.parent;
        }
        out.reverse();
        Some(cost)
    }

    /// Where the current or last search stands.
    #[must_use]
    pub fn status(&self) -> PlanStatus {
        self.status
    }

    /// States expanded by the current or last search.
    #[must_use]
    pub fn expanded(&self) -> u32 {
        self.expanded
    }

    /// FNV-1a over the search state that decides what [`Planner::advance`] does next: the
    /// request, the nodes, the open list and the status.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut d = Digest::new();
        d.write_u8(self.status.code());
        d.write_u32(self.expanded);
        d.write_u32(self.max_expansions);
        d.write_u64(self.start.0);
        d.write_u64(self.goal.mask);
        d.write_u64(self.goal.values);
        d.write_u32(self.reach);
        d.write_fixed(self.min_cost);
        d.write_len(self.usable.len());
        for (&usable, &cost) in self.usable.iter().zip(&self.costs) {
            d.write_bool(usable);
            d.write_fixed(cost);
        }
        d.write_len(self.nodes.len());
        for n in &self.nodes {
            d.write_u64(n.state.0);
            d.write_fixed(n.g);
            d.write_fixed(n.h);
            d.write_u32(n.parent);
            d.write_u16(n.action);
            d.write_bool(n.closed);
        }
        d.write_len(self.open.len());
        for e in &self.open {
            d.write_fixed(e.f);
            d.write_fixed(e.h);
            d.write_u64(e.seq);
            d.write_u32(e.node);
            d.write_fixed(e.g);
        }
        d.write_u64(self.seq);
        d.write_u32(self.found);
        d.finish()
    }

    fn heuristic(&self, state: WorldState) -> Fixed {
        let missing = self.goal.unsatisfied(state);
        if missing == 0 || self.reach == 0 {
            return Fixed::ZERO;
        }
        let steps = i32::try_from(missing.div_ceil(self.reach)).unwrap_or(i32::MAX);
        self.min_cost * Fixed::from_int(steps)
    }

    fn add_node(&mut self, state: WorldState, g: Fixed, h: Fixed, parent: u32, action: u16) {
        if (self.nodes.len() + 1) * 2 > self.table.len() {
            self.grow();
        }
        let index = self.nodes.len() as u32;
        self.nodes.push(SearchNode {
            state,
            g,
            h,
            parent,
            action,
            closed: false,
        });
        insert_slot(&mut self.table, self.stamp, state.0, index);
        self.push_open(index, g, h);
    }

    /// Double the table (at least 64 slots) and re-insert every node of this search.
    fn grow(&mut self) {
        let len = (self.table.len() * 2).max(64);
        self.table.clear();
        self.table.resize(len, Slot::default());
        for (i, node) in self.nodes.iter().enumerate() {
            insert_slot(&mut self.table, self.stamp, node.state.0, i as u32);
        }
    }

    fn expand(&mut self, domain: &Domain, index: u32, node: SearchNode) {
        self.nodes[index as usize].closed = true;
        for (i, action) in domain.actions.iter().enumerate() {
            if !self.usable[i] || !action.pre.satisfied_by(node.state) {
                continue;
            }
            let next = action.effects.apply(node.state);
            if next == node.state {
                continue;
            }
            let g = node.g + self.costs[i];
            match find_slot(&self.table, self.stamp, next.0) {
                None => {
                    let h = self.heuristic(next);
                    self.add_node(next, g, h, index, i as u16);
                }
                Some(at) => {
                    let other = &mut self.nodes[at as usize];
                    if other.closed || g >= other.g {
                        continue;
                    }
                    other.g = g;
                    other.parent = index;
                    other.action = i as u16;
                    let h = other.h;
                    self.push_open(at, g, h);
                }
            }
        }
    }

    fn push_open(&mut self, node: u32, g: Fixed, h: Fixed) {
        let entry = OpenEntry {
            f: g + h,
            h,
            seq: self.seq,
            node,
            g,
        };
        self.seq += 1;
        self.open.push(entry);
        let mut i = self.open.len() - 1;
        while i > 0 {
            let parent = (i - 1) / 2;
            if !self.open[i].before(&self.open[parent]) {
                break;
            }
            self.open.swap(i, parent);
            i = parent;
        }
    }

    fn pop_open(&mut self) {
        if self.open.is_empty() {
            return;
        }
        self.open.swap_remove(0);
        let len = self.open.len();
        let mut i = 0;
        loop {
            let left = 2 * i + 1;
            let right = left + 1;
            let mut best = i;
            if left < len && self.open[left].before(&self.open[best]) {
                best = left;
            }
            if right < len && self.open[right].before(&self.open[best]) {
                best = right;
            }
            if best == i {
                break;
            }
            self.open.swap(i, best);
            i = best;
        }
    }
}

/// How a [`PlanRunner`] paces its decisions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RunnerConfig {
    /// States one plan may expand before the planner gives up on that goal.
    pub max_expansions: u32,
    /// Ticks between goal selections while a plan runs (0 = every tick). Without a plan the
    /// runner selects every tick.
    pub goal_interval: u32,
    /// Ticks an action that failed is left out of planning.
    pub fail_cooldown: u32,
    /// Ticks before a goal that could not be planned is tried again.
    pub retry_interval: u32,
}

impl Default for RunnerConfig {
    /// 1024 expansions, goals every 10 ticks, failed actions out for 30, retries after 10.
    fn default() -> Self {
        RunnerConfig {
            max_expansions: 1024,
            goal_interval: 10,
            fail_cooldown: 30,
            retry_interval: 10,
        }
    }
}

/// One agent's planning state: its goal, its plan, the step it is on and what it expects the
/// world to look like, plus action cooldowns and goal retry times.
///
/// Each tick the runner:
/// 1. Checks the plan against the world. The plan is dropped when the world differs from the
///    state the plan expects before the current step on any fact the rest of the plan or the
///    goal relies on (facts the running step itself changes are exempt while it runs), when
///    the current step's context condition fails, or after [`PlanRunner::invalidate`].
/// 2. Selects a goal when it has no plan or the goal interval has come round: goals not yet
///    met, highest priority first (ties to the lower index), skipping goals waiting to be
///    retried. A goal with a running plan keeps it while it stays first; otherwise each goal
///    is planned in turn until one gets a plan. A goal that gets none waits `retry_interval`.
/// 3. A step that was running when its plan was dropped keeps running when the new plan starts
///    with the same action; otherwise it is aborted through [`Tasks::abort`].
/// 4. Runs the current step. `Running` returns `Running`; `Success` moves to the next step
///    (returning `Running`) or, after the last step, returns `Success` and clears the plan;
///    `Failure` puts the action on cooldown, clears the plan and returns `Failure`.
///
/// With no plan to run, `tick` returns `Failure`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanRunner {
    config: RunnerConfig,
    goal: Option<u16>,
    /// The goal's priority when it was last selected, for debug output.
    priority: Fixed,
    plan: Vec<u16>,
    tasks: Vec<TaskId>,
    step_costs: Vec<Fixed>,
    /// The world the plan expects before each step, and after the last.
    expected: Vec<WorldState>,
    /// Per step: the facts the goal and the steps from here on rely on.
    needed: Vec<u64>,
    step: usize,
    running: bool,
    call: TaskCall,
    invalid: bool,
    next_select: u64,
    cooldown_until: Vec<u64>,
    retry_at: Vec<u64>,
    usable: Vec<bool>,
    costs: Vec<Fixed>,
    priorities: Vec<Fixed>,
    order: Vec<u16>,
    candidate: Vec<u16>,
}

impl PlanRunner {
    /// A runner for `domain` with no goal yet. Everything it will need is allocated here (plans
    /// longer than 16 steps grow their storage once).
    #[must_use]
    pub fn new(domain: &Domain, config: RunnerConfig) -> Self {
        let actions = domain.actions.len();
        let goals = domain.goals.len();
        PlanRunner {
            config,
            goal: None,
            priority: Fixed::ZERO,
            plan: Vec::with_capacity(PLAN_CAPACITY),
            tasks: Vec::with_capacity(PLAN_CAPACITY),
            step_costs: Vec::with_capacity(PLAN_CAPACITY),
            expected: Vec::with_capacity(PLAN_CAPACITY + 1),
            needed: Vec::with_capacity(PLAN_CAPACITY),
            step: 0,
            running: false,
            call: TaskCall::default(),
            invalid: false,
            next_select: 0,
            cooldown_until: vec![0; actions],
            retry_at: vec![0; goals],
            usable: vec![false; actions],
            costs: vec![Fixed::ZERO; actions],
            priorities: vec![Fixed::ZERO; goals],
            order: Vec::with_capacity(goals),
            candidate: Vec::with_capacity(PLAN_CAPACITY),
        }
    }

    /// The configuration the runner was made with.
    #[must_use]
    pub fn config(&self) -> RunnerConfig {
        self.config
    }

    /// The goal being pursued (or just finished or failed), if any.
    #[must_use]
    pub fn goal(&self) -> Option<u16> {
        self.goal
    }

    /// The current plan's action indices (empty without a plan).
    #[must_use]
    pub fn plan(&self) -> &[u16] {
        &self.plan
    }

    /// The index of the current step in [`PlanRunner::plan`], if there is a plan.
    #[must_use]
    pub fn step(&self) -> Option<usize> {
        (self.step < self.plan.len()).then_some(self.step)
    }

    /// Force a replan and a fresh goal selection on the next tick, and let goals waiting to be
    /// retried be tried again.
    pub fn invalidate(&mut self) {
        self.invalid = true;
        self.next_select = 0;
        self.retry_at.fill(0);
    }

    /// Stop: abort the running step through [`Tasks::abort`] and forget the plan and the goal.
    /// The next tick starts over.
    pub fn abort<G: Tasks>(&mut self, game: &mut G, ctx: &mut Context<'_>) {
        if let Some((_, task)) = self.release() {
            game.abort(task, &mut self.call, ctx);
        }
        self.goal = None;
    }

    /// Decide and act for one tick (see [`PlanRunner`] for the order of things). `world` is the
    /// agent's view of the facts now. Pass the same domain as to [`Self::new`].
    /// If its action or goal count differs, returns [`Status::Failure`] without running a task.
    pub fn tick<G: Tasks + PlannerHooks>(
        &mut self,
        domain: &Domain,
        planner: &mut Planner,
        world: WorldState,
        game: &mut G,
        ctx: &mut Context<'_>,
    ) -> Status {
        if !self.fits(domain) {
            return Status::Failure;
        }
        let mut interrupted = None;
        if !self.plan.is_empty() && (self.invalid || !self.holds(domain, world, game, ctx)) {
            interrupted = self.release();
        }
        self.invalid = false;
        if self.plan.is_empty() || ctx.tick >= self.next_select {
            self.next_select = ctx
                .tick
                .saturating_add(u64::from(self.config.goal_interval));
            self.select(domain, planner, world, game, ctx, &mut interrupted);
        }
        if let Some((action, task)) = interrupted {
            if !self.running && self.step == 0 && self.plan.first() == Some(&action) {
                // The new plan starts with the interrupted action: it keeps running.
                self.running = true;
                self.call.source = 0;
            } else {
                game.abort(task, &mut self.call, ctx);
            }
        }
        self.run_step(game, ctx)
    }

    /// A [`DebugKind::Goal`] line for the goal (value = priority when selected), then one
    /// [`DebugKind::Step`] line per plan step (value = cost; finished steps show `Success`, the
    /// running one `Running`; the current step is active).
    pub fn inspect(&self, domain: &Domain, out: &mut DebugSnapshot) {
        let Some(goal) = self.goal else {
            return;
        };
        let name = domain.goal(goal).map_or("", |g| g.name.as_str());
        out.push(
            0,
            DebugKind::Goal,
            u64::from(goal),
            true,
            None,
            self.priority,
            name,
        );
        for (k, &action) in self.plan.iter().enumerate() {
            let status = if k < self.step {
                Some(Status::Success)
            } else if k == self.step && self.running {
                Some(Status::Running)
            } else {
                None
            };
            let name = domain.action(action).map_or("", |a| a.name.as_str());
            let cost = self.step_costs.get(k).copied().unwrap_or(Fixed::ZERO);
            out.push(
                1,
                DebugKind::Step,
                k as u64,
                k == self.step,
                status,
                cost,
                name,
            );
        }
    }

    /// FNV-1a over everything that can change what the runner does next: goal, plan, step,
    /// task memory, expectations, cooldowns, retry times and selection timing.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut d = Digest::new();
        d.write_u16(self.goal.unwrap_or(NO_GOAL));
        d.write_bool(self.goal.is_some());
        d.write_len(self.plan.len());
        for &a in &self.plan {
            d.write_u16(a);
        }
        d.write_len(self.step);
        d.write_bool(self.running);
        d.write_bool(self.call.first);
        for &m in &self.call.memory {
            d.write_i64(m);
        }
        d.write_u32(self.call.source);
        d.write_bool(self.invalid);
        d.write_u64(self.next_select);
        d.write_len(self.expected.len());
        for e in &self.expected {
            d.write_u64(e.0);
        }
        d.write_len(self.needed.len());
        for &n in &self.needed {
            d.write_u64(n);
        }
        d.write_len(self.cooldown_until.len());
        for &c in &self.cooldown_until {
            d.write_u64(c);
        }
        d.write_len(self.retry_at.len());
        for &r in &self.retry_at {
            d.write_u64(r);
        }
        d.finish()
    }

    /// Whether this runner was made for a domain of this shape.
    fn fits(&self, domain: &Domain) -> bool {
        self.cooldown_until.len() == domain.actions.len()
            && self.retry_at.len() == domain.goals.len()
    }

    /// Whether the world still matches what the plan expects before the current step.
    fn holds<G: Conditions>(
        &self,
        domain: &Domain,
        world: WorldState,
        game: &mut G,
        ctx: &mut Context<'_>,
    ) -> bool {
        let (Some(&action), Some(expected), Some(&needed)) = (
            self.plan.get(self.step),
            self.expected.get(self.step),
            self.needed.get(self.step),
        ) else {
            return false;
        };
        // The plan holds indices from this domain and tick checked the action count.
        let action = &domain.actions[usize::from(action)];
        let mut mask = needed;
        if self.running {
            mask &= !action.effects.mask;
        }
        if (world.0 ^ expected.0) & mask != 0 {
            return false;
        }
        action.context.is_none_or(|c| c.evaluate(game, ctx))
    }

    /// Drop the plan. Returns the action and task of a step that was running, which the caller
    /// must either resume or abort.
    fn release(&mut self) -> Option<(u16, TaskId)> {
        let interrupted = if self.running {
            self.plan
                .get(self.step)
                .copied()
                .zip(self.tasks.get(self.step).copied())
        } else {
            None
        };
        self.plan.clear();
        self.tasks.clear();
        self.step_costs.clear();
        self.expected.clear();
        self.needed.clear();
        self.step = 0;
        self.running = false;
        interrupted
    }

    /// Rank the goals and keep or replace the plan.
    fn select<G: Tasks + PlannerHooks>(
        &mut self,
        domain: &Domain,
        planner: &mut Planner,
        world: WorldState,
        game: &mut G,
        ctx: &mut Context<'_>,
        interrupted: &mut Option<(u16, TaskId)>,
    ) {
        let now = ctx.tick;
        let current = if self.plan.is_empty() {
            None
        } else {
            self.goal
        };
        self.order.clear();
        for (i, goal) in domain.goals.iter().enumerate() {
            let id = i as u16;
            if current != Some(id) && (goal.condition.satisfied_by(world) || now < self.retry_at[i])
            {
                continue;
            }
            self.priorities[i] = game.priority(id, goal.priority, ctx);
            self.order.push(id);
        }
        let priorities = &self.priorities;
        self.order.sort_unstable_by(|&a, &b| {
            priorities[usize::from(b)]
                .cmp(&priorities[usize::from(a)])
                .then(a.cmp(&b))
        });

        let mut prepared = false;
        for k in 0..self.order.len() {
            let id = self.order[k];
            let i = usize::from(id);
            if current == Some(id) {
                self.priority = self.priorities[i];
                return;
            }
            if !prepared {
                self.prepare(domain, game, ctx);
                prepared = true;
            }
            let condition = domain.goals[i].condition;
            let (status, _) = planner.plan(
                domain,
                world,
                condition,
                &self.usable,
                &self.costs,
                self.config.max_expansions,
                &mut self.candidate,
            );
            if status == PlanStatus::Found {
                if current.is_some() {
                    *interrupted = self.release();
                }
                core::mem::swap(&mut self.plan, &mut self.candidate);
                self.install(domain, world, id);
                return;
            }
            self.retry_at[i] = now.saturating_add(u64::from(self.config.retry_interval));
        }
        // Any current goal is included in order and returns inside the loop.
        self.goal = None;
    }

    /// Fill the usable mask and the cost table for this round of planning.
    fn prepare<G: Tasks + PlannerHooks>(
        &mut self,
        domain: &Domain,
        game: &mut G,
        ctx: &mut Context<'_>,
    ) {
        let now = ctx.tick;
        for (i, action) in domain.actions.iter().enumerate() {
            let usable = now >= self.cooldown_until[i]
                && action.context.is_none_or(|c| c.evaluate(game, ctx));
            self.usable[i] = usable;
            self.costs[i] = if usable {
                game.cost(i as u16, action.cost, ctx).max(Fixed::ZERO)
            } else {
                action.cost
            };
        }
    }

    /// Adopt the plan now in `self.plan` for `goal`, made from `world`.
    fn install(&mut self, domain: &Domain, world: WorldState, goal: u16) {
        self.goal = Some(goal);
        self.priority = self.priorities[usize::from(goal)];
        self.step = 0;
        self.running = false;
        self.tasks.clear();
        self.step_costs.clear();
        self.expected.clear();
        self.needed.clear();
        let mut state = world;
        self.expected.push(state);
        let mut needed = domain.goals[usize::from(goal)].condition.mask;
        for &a in &self.plan {
            let action = &domain.actions[usize::from(a)];
            self.tasks.push(action.task);
            self.step_costs.push(self.costs[usize::from(a)]);
            state = action.effects.apply(state);
            self.expected.push(state);
        }
        self.needed.resize(self.plan.len(), 0);
        for k in (0..self.plan.len()).rev() {
            needed |= domain.actions[usize::from(self.plan[k])].pre.mask;
            self.needed[k] = needed;
        }
    }

    fn run_step<G: Tasks>(&mut self, game: &mut G, ctx: &mut Context<'_>) -> Status {
        let (Some(&action), Some(&task)) = (self.plan.get(self.step), self.tasks.get(self.step))
        else {
            return Status::Failure;
        };
        if !self.running {
            self.call = TaskCall {
                first: true,
                memory: [0; TASK_MEMORY],
                source: self.step as u32,
            };
            self.running = true;
        }
        let status = game.run(task, &mut self.call, ctx);
        self.call.first = false;
        match status {
            Status::Running => Status::Running,
            Status::Success => {
                self.running = false;
                self.step += 1;
                if self.step < self.plan.len() {
                    return Status::Running;
                }
                self.release();
                Status::Success
            }
            Status::Failure => {
                self.running = false;
                self.cooldown_until[usize::from(action)] = ctx
                    .tick
                    .saturating_add(u64::from(self.config.fail_cooldown));
                self.release();
                Status::Failure
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use core::num::NonZeroU32;

    use renew_rng::{Rng, Seed, StreamId};

    use super::*;
    use crate::{BlackboardSchema, Blackboards, BoardId, ConditionId};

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

    /// Scripted tasks: each task returns its entry in `results`; calls are logged.
    #[derive(Default)]
    struct Game {
        results: Vec<Status>,
        log: Vec<String>,
        priority: Vec<Option<Fixed>>,
        flags: Vec<bool>,
    }

    impl Conditions for Game {
        fn condition(&mut self, c: ConditionId, _: &mut Context<'_>) -> bool {
            self.flags.get(c.0 as usize).copied().unwrap_or(true)
        }
    }

    impl Tasks for Game {
        fn run(&mut self, task: TaskId, call: &mut TaskCall, _: &mut Context<'_>) -> Status {
            call.memory[0] += 1;
            self.log
                .push(format!("run {} {} {}", task.0, call.first, call.memory[0]));
            self.results
                .get(task.0 as usize)
                .copied()
                .unwrap_or(Status::Running)
        }
        fn abort(&mut self, task: TaskId, _: &mut TaskCall, _: &mut Context<'_>) {
            self.log.push(format!("abort {}", task.0));
        }
    }

    impl PlannerHooks for Game {
        fn priority(&mut self, goal: u16, base: Fixed, _: &mut Context<'_>) -> Fixed {
            self.priority
                .get(usize::from(goal))
                .copied()
                .flatten()
                .unwrap_or(base)
        }
    }

    impl Game {
        fn last(&self, n: usize) -> Vec<&str> {
            let start = self.log.len().saturating_sub(n);
            self.log[start..].iter().map(String::as_str).collect()
        }
    }

    fn int(v: i32) -> Fixed {
        Fixed::from_int(v)
    }

    /// Facts: 0 axe, 1 wood, 2 rested. Actions: 0 get axe (2), 1 chop (3, needs the axe),
    /// 2 buy wood (10), 3 sleep (1). Goals: 0 wood (priority 1), 1 rest (priority 2).
    fn woodland() -> Domain {
        let mut b = DomainBuilder::new();
        let axe = b.fact("axe").unwrap();
        let wood = b.fact("wood").unwrap();
        let rested = b.fact("rested").unwrap();
        assert_eq!(
            b.fact("wood").unwrap(),
            wood,
            "declaring twice finds the fact"
        );
        b.action(GoapAction::new("get axe", TaskId(0), int(2)).causes(axe, true))
            .unwrap();
        b.action(
            GoapAction::new("chop", TaskId(1), int(3))
                .requires(axe, true)
                .causes(wood, true),
        )
        .unwrap();
        b.action(GoapAction::new("buy", TaskId(2), int(10)).causes(wood, true))
            .unwrap();
        b.action(GoapAction::new("sleep", TaskId(3), int(1)).causes(rested, true))
            .unwrap();
        b.goal(Goal::new("wood", FactSet::new().with(wood, true), int(1)))
            .unwrap();
        b.goal(Goal::new("rest", FactSet::new().with(rested, true), int(2)))
            .unwrap();
        b.build().unwrap()
    }

    const AXE: Fact = Fact(0);
    const WOOD: Fact = Fact(1);
    const RESTED: Fact = Fact(2);

    #[test]
    fn fact_sets_compare_and_apply() {
        let set = FactSet::new().with(Fact(1), true).with(Fact(3), false);
        assert_eq!((set.mask, set.values), (0b1010, 0b0010));
        assert_eq!(set.get(Fact(3)), Some(false));
        assert_eq!(set.get(Fact(0)), None);
        assert!(set.satisfied_by(WorldState(0b0110)));
        assert_eq!(set.unsatisfied(WorldState(0b1000)), 2);
        assert_eq!(set.apply(WorldState(0b1001)), WorldState(0b0011));
        let mut w = WorldState::default();
        w.set(Fact(63), true);
        assert!(w.get(Fact(63)));
        assert_eq!(w.with(Fact(64), true), w, "facts past 63 are ignored");
        assert_eq!(set.len(), 2);
        assert!(FactSet::new().is_empty());
    }

    #[test]
    fn build_checks_facts_values_and_costs() {
        let mut b = DomainBuilder::new();
        for i in 0..MAX_FACTS {
            b.fact(&format!("f{i}")).unwrap();
        }
        assert_eq!(b.fact("one more"), Err(AiError::TooManyFacts));

        let mut b = DomainBuilder::new();
        let f = b.fact("f").unwrap();
        b.action(GoapAction::new("a", TaskId(0), int(1)).causes(Fact(4), true))
            .unwrap();
        assert_eq!(b.build().unwrap_err(), AiError::InvalidHandle);

        let mut b = DomainBuilder::new();
        b.fact("f").unwrap();
        b.action(GoapAction::new("a", TaskId(0), int(-1)).causes(f, true))
            .unwrap();
        assert_eq!(b.build().unwrap_err(), AiError::InvalidParameter);

        let mut b = DomainBuilder::new();
        b.fact("f").unwrap();
        let mut bad = FactSet::new();
        bad.values = 1;
        b.goal(Goal::new("g", bad, int(1))).unwrap();
        assert_eq!(b.build().unwrap_err(), AiError::InvalidParameter);

        let d = woodland();
        assert_eq!(d.fact_count(), 3);
        assert_eq!(d.fact_name(WOOD), "wood");
        assert_eq!(d.find_fact("rested"), Some(RESTED));
        assert_eq!(d.action(1).map(|a| a.name.as_str()), Some("chop"));
    }

    #[test]
    fn a_cheap_two_step_plan_beats_an_expensive_single_step() {
        let d = woodland();
        let wood = d.goal(0).unwrap().condition;
        let mut p = Planner::new();
        let mut out = Vec::new();
        let start = WorldState(0);

        let (s, c) = p.plan(&d, start, wood, &[], &[], 100, &mut out);
        assert_eq!(
            (s, c, out.as_slice()),
            (PlanStatus::Found, int(5), &[0, 1][..])
        );

        let (s, c) = p.plan(&d, start.with(AXE, true), wood, &[], &[], 100, &mut out);
        assert_eq!(
            (s, c, out.as_slice()),
            (PlanStatus::Found, int(3), &[1][..])
        );

        // Dynamic costs and the usable mask change the answer.
        let costs = [int(2), int(20), int(10), int(1)];
        p.plan(&d, start, wood, &[], &costs, 100, &mut out);
        assert_eq!(out, [2]);
        p.plan(&d, start, wood, &[false], &[], 100, &mut out);
        assert_eq!(out, [2]);

        // Costs past the ceiling are clamped, so "avoid" costs still add up and compare: one
        // step at the ceiling beats two steps that include it.
        let costs = [int(1), Fixed::MAX, Fixed::MAX, int(1)];
        let (s, c) = p.plan(&d, start, wood, &[], &costs, 100, &mut out);
        assert_eq!(
            (s, c, out.as_slice()),
            (PlanStatus::Found, MAX_ACTION_COST, &[2][..])
        );

        // A goal already met: an empty plan, found without expanding anything.
        let (s, c) = p.plan(&d, start.with(WOOD, true), wood, &[], &[], 0, &mut out);
        assert_eq!(
            (s, c, out.len(), p.expanded()),
            (PlanStatus::Found, Fixed::ZERO, 0, 0)
        );
    }

    /// Facts 0..=5 in a chain: action i needs fact i and sets fact i + 1, cost 1.
    fn chain() -> Domain {
        let mut b = DomainBuilder::new();
        let facts: Vec<Fact> = (0..7).map(|i| b.fact(&format!("f{i}")).unwrap()).collect();
        for i in 0..5 {
            b.action(
                GoapAction::new(&format!("step {i}"), TaskId(i), int(1))
                    .requires(facts[i as usize], true)
                    .causes(facts[i as usize + 1], true),
            )
            .unwrap();
        }
        b.build().unwrap()
    }

    #[test]
    fn budgets_unreachable_goals_and_incremental_search() {
        let d = chain();
        let start = WorldState(1);
        let goal = FactSet::new().with(Fact(5), true);
        let mut p = Planner::new();
        let mut out = Vec::new();
        assert_eq!(
            p.plan(&d, start, goal, &[], &[], 4, &mut out).0,
            PlanStatus::OutOfBudget
        );
        assert_eq!(out, []);
        let (s, c) = p.plan(&d, start, goal, &[], &[], 5, &mut out);
        assert_eq!(
            (s, c, out.as_slice()),
            (PlanStatus::Found, int(5), &[0, 1, 2, 3, 4][..])
        );

        let never = FactSet::new().with(Fact(6), true);
        assert_eq!(
            p.plan(&d, start, never, &[], &[], 100, &mut out).0,
            PlanStatus::NoPlan
        );

        p.begin(&d, start, goal, &[], &[], 100);
        let mut rounds = 0;
        while p.advance(&d, 2) == PlanStatus::Searching {
            rounds += 1;
        }
        assert_eq!(rounds, 2);
        assert_eq!(p.status(), PlanStatus::Found);
        let mut again = Vec::new();
        assert_eq!(p.take_plan(&mut again), Some(int(5)));
        assert_eq!(again, [0, 1, 2, 3, 4]);
        let digest = p.digest();
        p.begin(&d, start, goal, &[], &[], 100);
        while p.advance(&d, 1) == PlanStatus::Searching {}
        assert_eq!(p.digest(), digest, "the same search ends in the same state");
    }

    fn below(rng: &mut Rng, n: u32) -> u32 {
        rng.below_u32(NonZeroU32::new(n).unwrap())
    }

    /// The cheapest cost of any action sequence of at most `depth` steps that meets `goal`.
    fn brute(d: &Domain, state: WorldState, goal: FactSet, depth: u32) -> Option<Fixed> {
        let mut best = goal.satisfied_by(state).then_some(Fixed::ZERO);
        if depth == 0 {
            return best;
        }
        for a in d.actions() {
            if !a.pre.satisfied_by(state) {
                continue;
            }
            if let Some(rest) = brute(d, a.effects.apply(state), goal, depth - 1) {
                let c = a.cost + rest;
                best = Some(best.map_or(c, |b| b.min(c)));
            }
        }
        best
    }

    #[test]
    fn plans_are_optimal_against_brute_force() {
        let mut found = 0;
        for seed in 0..40 {
            let mut rng = Rng::new(Seed::from_u64(seed), StreamId::from_u64(7));
            let mut b = DomainBuilder::new();
            let facts: Vec<Fact> = (0..5).map(|i| b.fact(&format!("f{i}")).unwrap()).collect();
            for a in 0..7 {
                let cost = int(i32::try_from(below(&mut rng, 6)).unwrap());
                let mut action = GoapAction::new(&format!("a{a}"), TaskId(a), cost);
                for &f in &facts {
                    match below(&mut rng, 6) {
                        0 => action = action.requires(f, true),
                        1 => action = action.requires(f, false),
                        _ => {}
                    }
                    match below(&mut rng, 4) {
                        0 => action = action.causes(f, true),
                        1 => action = action.causes(f, false),
                        _ => {}
                    }
                }
                b.action(action).unwrap();
            }
            let d = b.build().unwrap();
            let start = WorldState(u64::from(below(&mut rng, 32)));
            let mut goal = FactSet::new();
            for &f in &facts {
                if below(&mut rng, 2) == 0 {
                    goal = goal.with(f, below(&mut rng, 2) == 0);
                }
            }
            let mut p = Planner::new();
            let mut out = Vec::new();
            let (status, cost) = p.plan(&d, start, goal, &[], &[], 10_000, &mut out);
            let reference = brute(&d, start, goal, out.len().max(4) as u32);
            if status == PlanStatus::Found {
                found += 1;
                // The plan is valid and costs what it says.
                let mut state = start;
                let mut total = Fixed::ZERO;
                for &a in &out {
                    let action = d.action(a).unwrap();
                    assert!(action.pre.satisfied_by(state), "seed {seed}");
                    state = action.effects.apply(state);
                    total += action.cost;
                }
                assert!(goal.satisfied_by(state), "seed {seed}");
                assert_eq!(total, cost, "seed {seed}");
                assert_eq!(reference, Some(cost), "seed {seed}");
            } else {
                assert_eq!(status, PlanStatus::NoPlan, "seed {seed}");
            }
            if let Some(best) = reference {
                assert_eq!(status, PlanStatus::Found, "seed {seed}");
                assert!(cost <= best, "seed {seed}");
            }
        }
        assert!(
            found >= 20,
            "the random domains should mostly be solvable ({found})"
        );
    }

    fn runner(d: &Domain, config: RunnerConfig) -> (PlanRunner, Planner, World, Game) {
        let game = Game {
            results: vec![Status::Running; 4],
            ..Game::default()
        };
        (
            PlanRunner::new(d, config),
            Planner::new(),
            World::new(),
            game,
        )
    }

    #[test]
    fn the_runner_follows_its_plan_and_replans_when_a_relied_on_fact_changes() {
        let d = woodland();
        let (mut r, mut p, mut w, mut game) = runner(&d, RunnerConfig::default());
        // Rest is met, so the wood goal is the only one.
        let mut world = WorldState(0).with(RESTED, true);
        assert_eq!(
            r.tick(&d, &mut p, world, &mut game, &mut w.ctx(0)),
            Status::Running
        );
        assert_eq!(
            (r.goal(), r.plan(), r.step()),
            (Some(0), &[0, 1][..], Some(0))
        );

        game.results[0] = Status::Success;
        assert_eq!(
            r.tick(&d, &mut p, world, &mut game, &mut w.ctx(1)),
            Status::Running
        );
        assert_eq!(r.step(), Some(1));
        world.set(AXE, true);
        r.tick(&d, &mut p, world, &mut game, &mut w.ctx(2));
        r.tick(&d, &mut p, world, &mut game, &mut w.ctx(3));
        assert_eq!(game.last(2), ["run 1 true 1", "run 1 false 2"]);

        // The axe is lost: chopping relied on it, so the runner replans and starts over.
        world.set(AXE, false);
        game.results[0] = Status::Running;
        r.tick(&d, &mut p, world, &mut game, &mut w.ctx(4));
        assert_eq!(game.last(2), ["abort 1", "run 0 true 1"]);
        assert_eq!(r.plan(), [0, 1]);

        // A replan that starts with the running action keeps it running.
        game.results[0] = Status::Success;
        r.tick(&d, &mut p, world, &mut game, &mut w.ctx(5));
        world.set(AXE, true);
        r.tick(&d, &mut p, world, &mut game, &mut w.ctx(6));
        r.invalidate();
        r.tick(&d, &mut p, world, &mut game, &mut w.ctx(7));
        assert_eq!(r.plan(), [1]);
        assert_eq!(game.last(2), ["run 1 true 1", "run 1 false 2"]);

        let mut snap = DebugSnapshot::new();
        r.inspect(&d, &mut snap);
        assert_eq!(
            snap.to_string(),
            "* goal 0 wood = 1.000\n  * step 0 chop [Running] = 3.000\n"
        );

        game.results[1] = Status::Success;
        assert_eq!(
            r.tick(&d, &mut p, world, &mut game, &mut w.ctx(8)),
            Status::Success
        );
        assert_eq!(r.plan(), []);
        world.set(WOOD, true);
        assert_eq!(
            r.tick(&d, &mut p, world, &mut game, &mut w.ctx(9)),
            Status::Failure
        );
        assert_eq!(r.goal(), None, "every goal is met");
    }

    #[test]
    fn a_failed_action_cools_down_before_it_is_planned_again() {
        let d = woodland();
        let (mut r, mut p, mut w, mut game) = runner(&d, RunnerConfig::default());
        let world = WorldState(0).with(RESTED, true);
        game.results[0] = Status::Failure;
        assert_eq!(
            r.tick(&d, &mut p, world, &mut game, &mut w.ctx(0)),
            Status::Failure
        );
        assert_eq!(r.plan(), []);
        assert_eq!(
            r.tick(&d, &mut p, world, &mut game, &mut w.ctx(1)),
            Status::Running
        );
        assert_eq!(r.plan(), [2], "the axe is out for 30 ticks: buy instead");

        r.invalidate();
        r.tick(&d, &mut p, world, &mut game, &mut w.ctx(29));
        assert_eq!(r.plan(), [2]);
        assert_eq!(
            game.last(1),
            ["run 2 false 2"],
            "still buying, not restarted"
        );

        r.invalidate();
        game.results[0] = Status::Running;
        r.tick(&d, &mut p, world, &mut game, &mut w.ctx(30));
        assert_eq!(r.plan(), [0, 1]);
        assert_eq!(game.last(2), ["abort 2", "run 0 true 1"]);
    }

    #[test]
    fn goals_switch_by_priority_at_the_goal_interval() {
        let d = woodland();
        let config = RunnerConfig {
            goal_interval: 5,
            ..RunnerConfig::default()
        };
        let (mut r, mut p, mut w, mut game) = runner(&d, config);
        game.priority = vec![None, None];
        let world = WorldState(0);
        r.tick(&d, &mut p, world, &mut game, &mut w.ctx(0));
        assert_eq!(
            (r.goal(), r.plan()),
            (Some(1), &[3][..]),
            "rest outranks wood"
        );

        game.priority[0] = Some(int(5));
        r.tick(&d, &mut p, world, &mut game, &mut w.ctx(4));
        assert_eq!(r.goal(), Some(1), "not before the interval");
        r.tick(&d, &mut p, world, &mut game, &mut w.ctx(5));
        assert_eq!((r.goal(), r.plan()), (Some(0), &[0, 1][..]));
        assert_eq!(game.last(2), ["abort 3", "run 0 true 1"]);

        // Equal priorities go to the lower index, so wood stays.
        game.priority[0] = Some(int(2));
        r.tick(&d, &mut p, world, &mut game, &mut w.ctx(10));
        assert_eq!(r.goal(), Some(0));

        r.abort(&mut game, &mut w.ctx(11));
        assert_eq!((r.goal(), r.plan()), (None, &[][..]));
        assert_eq!(game.last(1), ["abort 0"]);
    }

    #[test]
    fn unplannable_goals_fall_through_and_wait_to_be_retried() {
        let mut builder = DomainBuilder::new();
        let fly = builder.fact("flying").unwrap();
        let fed = builder.fact("fed").unwrap();
        let has_food = Condition::Game(ConditionId(0));
        builder
            .action(
                GoapAction::new("eat", TaskId(0), int(1))
                    .causes(fed, true)
                    .when(has_food),
            )
            .unwrap();
        builder
            .goal(Goal::new("fly", FactSet::new().with(fly, true), int(10)))
            .unwrap();
        builder
            .goal(Goal::new("eat", FactSet::new().with(fed, true), int(1)))
            .unwrap();
        let d = builder.build().unwrap();
        let (mut r, mut p, mut w, mut game) = runner(&d, RunnerConfig::default());
        game.flags = vec![false];
        let world = WorldState(0);
        assert_eq!(
            r.tick(&d, &mut p, world, &mut game, &mut w.ctx(0)),
            Status::Failure
        );
        assert_eq!(r.goal(), None);
        game.flags[0] = true;
        assert_eq!(
            r.tick(&d, &mut p, world, &mut game, &mut w.ctx(5)),
            Status::Failure
        );
        assert_eq!(
            r.tick(&d, &mut p, world, &mut game, &mut w.ctx(10)),
            Status::Running
        );
        assert_eq!(r.goal(), Some(1));

        // The context condition failing mid-run drops the plan.
        game.flags[0] = false;
        assert_eq!(
            r.tick(&d, &mut p, world, &mut game, &mut w.ctx(11)),
            Status::Failure
        );
        assert_eq!(game.last(1), ["abort 0"]);
    }

    #[test]
    fn the_same_inputs_give_the_same_digests() {
        let run = |axe_lost_at: u64| {
            let d = woodland();
            let (mut r, mut p, mut w, mut game) = runner(&d, RunnerConfig::default());
            let mut world = WorldState(0).with(RESTED, true);
            game.results[0] = Status::Success;
            for t in 0..12 {
                if t == 2 {
                    world.set(AXE, true);
                }
                if t == axe_lost_at {
                    world.set(AXE, false);
                }
                r.tick(&d, &mut p, world, &mut game, &mut w.ctx(t));
            }
            (r.digest(), p.digest())
        };
        assert_eq!(run(6), run(6));
        assert_ne!(run(6).0, run(100).0);
    }

    /// Review m8: actions that cannot matter to the goal (zero cost, unrelated effects) do not
    /// multiply the search.
    #[test]
    #[allow(clippy::many_single_char_names)]
    fn unrelated_zero_cost_actions_do_not_blow_the_budget() {
        let mut b = DomainBuilder::new();
        let chain: Vec<Fact> = (0..17).map(|i| b.fact(&format!("c{i}")).unwrap()).collect();
        let noise: Vec<Fact> = (0..7).map(|i| b.fact(&format!("n{i}")).unwrap()).collect();
        for i in 0..16 {
            b.action(
                GoapAction::new(&format!("step {i}"), TaskId(i), int(1))
                    .requires(chain[i as usize], true)
                    .causes(chain[i as usize + 1], true),
            )
            .unwrap();
        }
        for (i, &n) in noise.iter().enumerate() {
            b.action(
                GoapAction::new(&format!("fidget {i}"), TaskId(100), Fixed::ZERO).causes(n, true),
            )
            .unwrap();
        }
        let d = b.build().unwrap();
        let mut p = Planner::new();
        let mut out = Vec::new();
        let start = WorldState::default().with(chain[0], true);
        let goal = FactSet::new().with(chain[16], true);
        let (s, c) = p.plan(
            &d,
            start,
            goal,
            &[],
            &[],
            RunnerConfig::default().max_expansions,
            &mut out,
        );
        assert_eq!((s, c, out.len()), (PlanStatus::Found, int(16), 16));
        assert!(p.expanded() <= 32, "expanded {}", p.expanded());
    }

    #[test]
    fn the_last_fact_bit_and_the_action_and_goal_limits_are_independent() {
        let mut b = DomainBuilder::new();
        for i in 0..MAX_FACTS {
            b.fact(&format!("f{i}")).unwrap();
        }
        let top = Fact(63);
        let action = GoapAction::new("", TaskId(0), int(1)).causes(top, true);
        let goal = Goal::new("", FactSet::new().with(top, true), int(1));
        b.action(action.clone()).unwrap();
        b.goal(goal.clone()).unwrap();
        let domain = b.build().unwrap();
        assert_eq!(domain.goals(), core::slice::from_ref(&goal));
        for _ in 1..NO_ACTION {
            b.action(action.clone()).unwrap();
        }
        for _ in 1..NO_GOAL {
            b.goal(goal.clone()).unwrap();
        }
        assert_eq!(b.action(action), Err(AiError::TooLarge));
        assert_eq!(b.goal(goal), Err(AiError::TooLarge));
    }

    #[test]
    fn a_tiny_planner_grows_and_reuses_its_table_after_stamp_wrap() {
        use PlanStatus::{Found, Idle, NoPlan, OutOfBudget, Searching};
        let d = woodland();
        let mut p = Planner::with_capacity(1);
        let mut out = Vec::new();
        assert_eq!(Planner::default().advance(&d, 1), PlanStatus::Idle);
        insert_slot(&mut [], 1, 2, 3);
        assert_eq!(find_slot(&[], 1, 2), None);
        p.pop_open();
        assert_eq!(p.open.len(), 0);
        p.stamp = u32::MAX;
        let result = p.plan(
            &d,
            WorldState(0),
            d.goals()[0].condition,
            &[],
            &[],
            100,
            &mut out,
        );
        assert_eq!(result, (PlanStatus::Found, int(5)));
        assert_eq!(out, [0, 1]);
        assert_eq!(p.stamp, 1);
        assert!(p.table.len() > 2);
        for (i, node) in p.nodes.iter().enumerate() {
            assert_eq!(find_slot(&p.table, p.stamp, node.state.0), Some(i as u32));
        }
        assert_eq!(
            [Idle, Searching, Found, NoPlan, OutOfBudget].map(PlanStatus::code),
            [0, 1, 2, 3, 4]
        );
    }

    #[test]
    fn inspection_shows_finished_and_upcoming_actions_and_abort_is_idempotent() {
        let domain = woodland();
        let cfg = RunnerConfig::default();
        let (mut r, mut p, mut w, mut g) = runner(&domain, cfg);
        assert_eq!(r.config(), cfg);
        let mut snapshot = DebugSnapshot::new();
        r.inspect(&domain, &mut snapshot);
        assert!(snapshot.is_empty());
        let mut world = WorldState(0).with(RESTED, true);
        assert!(!r.holds(&domain, world, &mut g, &mut w.ctx(0)));
        g.results[0] = Status::Success;
        assert_eq!(
            r.tick(&domain, &mut p, world, &mut g, &mut w.ctx(1)),
            Status::Running
        );
        r.inspect(&domain, &mut snapshot);
        assert_eq!(snapshot.lines()[1].status, Some(Status::Success));
        assert_eq!(snapshot.lines()[2].status, None);
        world.set(AXE, true);
        r.tick(&domain, &mut p, world, &mut g, &mut w.ctx(2));
        r.abort(&mut g, &mut w.ctx(3));
        r.abort(&mut g, &mut w.ctx(4));
        assert_eq!(g.last(2), ["run 1 true 1", "abort 1"]);
        assert!(r.goal().is_none());
    }

    #[test]
    fn changing_domain_size_during_search_refuses_to_act() {
        let d = woodland();
        let other = DomainBuilder::new().build().unwrap();
        let (mut runner, mut planner, mut world, mut game) = runner(&d, RunnerConfig::default());
        let start = WorldState(0);
        planner.begin(&d, start, d.goals()[0].condition, &[], &[], 10);
        assert_eq!(planner.advance(&other, 5), PlanStatus::NoPlan);
        assert_eq!(
            runner.tick(&other, &mut planner, start, &mut game, &mut world.ctx(1)),
            Status::Failure
        );
        assert_eq!(game.log.len(), 0);
    }
}
